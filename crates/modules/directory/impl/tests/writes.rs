//! `DirectoryWriter` against a real database (ADR-0126 sections 2 to 4, plan DR3 task 5).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use serde_json::json;
use sqlx::Row;
use support::Fx;
use uuid::Uuid;
use wrapt_directory_api::{
    AssertOutcome, AssertionMethod, DirectoryError, DirectoryReads, DirectoryWrites, EntityKind,
    IdentifierKind, MergeMirror, OrganizationStatus, OrganizationUpsert, PersonStatus,
    RelationKind, RetractIdentifier, TrashOutcome,
};

const EMAIL: &str = "ada@alpha.example";

fn retract(fx: &Fx) -> RetractIdentifier {
    RetractIdentifier {
        project_id: fx.project,
        kind: IdentifierKind::Email,
        value: EMAIL.to_owned(),
    }
}

#[tokio::test]
async fn for_plugin_writes_its_own_source() {
    let fx = Fx::new().await;
    let p = fx.person(1, "Ada");
    let mut tx = fx.begin().await;
    let w = Fx::crm();
    w.upsert_person(&mut tx, &p).await.unwrap();
    let out = w
        .assert_identifier(&mut tx, &fx.email(p.id, EMAIL, AssertionMethod::Manual))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(out, AssertOutcome::Added);
    let sources: Vec<String> =
        sqlx::query_scalar("SELECT source_plugin FROM directory.identifier_assertion")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(sources, vec!["crm".to_owned()]);
    assert_eq!(fx.sources("person", p.id).await, vec!["crm".to_owned()]);
}

#[tokio::test]
async fn same_owner_support_adds_assertion() {
    let fx = Fx::new().await;
    let p = fx.person(1, "Ada");
    let mut tx = fx.begin().await;
    Fx::crm().upsert_person(&mut tx, &p).await.unwrap();
    let a = Fx::crm()
        .assert_identifier(&mut tx, &fx.email(p.id, EMAIL, AssertionMethod::Manual))
        .await
        .unwrap();
    let b = Fx::other()
        .assert_identifier(
            &mut tx,
            &fx.email(p.id, EMAIL, AssertionMethod::DomainExact),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!((a, b), (AssertOutcome::Added, AssertOutcome::Supported));
    assert_eq!(
        fx.count("SELECT count(*) FROM directory.identifier").await,
        1
    );
    assert_eq!(
        fx.count("SELECT count(*) FROM directory.identifier_assertion WHERE valid_to IS NULL")
            .await,
        2
    );
    let lineage = {
        use wrapt_directory_api::DirectoryReads;
        fx.reader().lineage(&fx.cx, p.id).await.unwrap()
    };
    let mut who: Vec<_> = lineage
        .identifier_assertions
        .iter()
        .map(|a| a.source_plugin.clone())
        .collect();
    who.sort();
    assert_eq!(who, ["crm", "fxdep"]);
}

#[tokio::test]
async fn competing_owner_is_conflict() {
    let fx = Fx::new().await;
    let (p1, p2) = (fx.person(1, "Ada"), fx.person(2, "Bea"));
    let mut tx = fx.begin().await;
    let w = Fx::crm();
    w.upsert_person(&mut tx, &p1).await.unwrap();
    w.upsert_person(&mut tx, &p2).await.unwrap();
    w.assert_identifier(&mut tx, &fx.email(p1.id, EMAIL, AssertionMethod::Manual))
        .await
        .unwrap();
    let out = Fx::other()
        .assert_identifier(&mut tx, &fx.email(p2.id, EMAIL, AssertionMethod::Manual))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(out, AssertOutcome::Conflict { owner: Some(p1.id) });
    assert_eq!(
        fx.count("SELECT count(*) FROM directory.identifier").await,
        1
    );
    assert_eq!(
        fx.count("SELECT count(*) FROM directory.identifier_assertion")
            .await,
        1
    );
    let row = sqlx::query("SELECT caller, subject_key, rule, result_ref FROM directory.decision")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(row.get::<String, _>("caller"), "fxdep");
    assert!(
        !row.get::<String, _>("subject_key")
            .contains("alpha.example")
    );
    assert!(!row.get::<String, _>("rule").contains("alpha.example"));
    assert!(
        row.get::<Option<String>, _>("result_ref")
            .unwrap()
            .contains(&p1.id.to_string())
    );
}

#[tokio::test]
async fn last_retraction_closes_owner() {
    let fx = Fx::new().await;
    let p = fx.person(1, "Ada");
    let mut tx = fx.begin().await;
    Fx::crm().upsert_person(&mut tx, &p).await.unwrap();
    Fx::crm()
        .assert_identifier(&mut tx, &fx.email(p.id, EMAIL, AssertionMethod::Manual))
        .await
        .unwrap();
    Fx::other()
        .assert_identifier(
            &mut tx,
            &fx.email(p.id, EMAIL, AssertionMethod::DomainExact),
        )
        .await
        .unwrap();
    Fx::crm()
        .retract_identifier(&mut tx, &retract(&fx))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        fx.count("SELECT count(*) FROM directory.identifier WHERE valid_to IS NULL")
            .await,
        1
    );
    let mut tx = fx.begin().await;
    Fx::other()
        .retract_identifier(&mut tx, &retract(&fx))
        .await
        .unwrap();
    // A repeated retraction is a no-op.
    Fx::other()
        .retract_identifier(&mut tx, &retract(&fx))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        fx.count("SELECT count(*) FROM directory.identifier WHERE valid_to IS NULL")
            .await,
        0
    );
    assert_eq!(
        fx.count("SELECT count(*) FROM directory.identifier").await,
        1
    );
    assert_eq!(
        fx.count("SELECT count(*) FROM directory.identifier_assertion WHERE valid_to IS NULL")
            .await,
        0
    );
}

#[tokio::test]
async fn sources_maintained_by_writes() {
    let fx = Fx::new().await;
    let p = fx.person(1, "Ada");
    let mut tx = fx.begin().await;
    Fx::crm().upsert_person(&mut tx, &p).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(fx.sources("person", p.id).await, ["crm"]);
    let mut tx = fx.begin().await;
    Fx::other()
        .assert_identifier(
            &mut tx,
            &fx.email(p.id, EMAIL, AssertionMethod::DomainExact),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(fx.sources("person", p.id).await, ["crm", "fxdep"]);
    let mut tx = fx.begin().await;
    Fx::other().purge_entity(&mut tx, p.id).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(fx.sources("person", p.id).await, ["crm"]);
    // The last source purging the entity deletes it.
    let mut tx = fx.begin().await;
    Fx::crm().purge_entity(&mut tx, p.id).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(fx.count("SELECT count(*) FROM directory.person").await, 0);
}

#[tokio::test]
async fn manual_beats_automatic() {
    let fx = Fx::new().await;
    let p = fx.person(1, "Ada");
    let w = Fx::crm();
    let mut tx = fx.begin().await;
    w.upsert_person(&mut tx, &p).await.unwrap();
    w.assert_identifier(&mut tx, &fx.email(p.id, EMAIL, AssertionMethod::Manual))
        .await
        .unwrap();
    // An automatic assertion never overwrites the manual one.
    w.assert_identifier(
        &mut tx,
        &fx.email(p.id, EMAIL, AssertionMethod::DomainExact),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let method: String = sqlx::query_scalar("SELECT method FROM directory.identifier_assertion")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(method, "manual");
    // Manual overwrites automatic.
    let e2 = "bea@alpha.example";
    let mut tx = fx.begin().await;
    w.assert_identifier(&mut tx, &fx.email(p.id, e2, AssertionMethod::DomainExact))
        .await
        .unwrap();
    w.assert_identifier(&mut tx, &fx.email(p.id, e2, AssertionMethod::Manual))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let method: String = sqlx::query_scalar(
        "SELECT a.method FROM directory.identifier_assertion a \
         JOIN directory.identifier i ON i.id = a.identifier_id WHERE i.value_norm = $1",
    )
    .bind(e2)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(method, "manual");
}

#[tokio::test]
async fn fence_refuses_writes_except_privacy() {
    let fx = Fx::new().await;
    let p = fx.person(1, "Ada");
    let w = Fx::crm();
    let mut tx = fx.begin().await;
    w.upsert_person(&mut tx, &p).await.unwrap();
    tx.commit().await.unwrap();
    sqlx::query("UPDATE directory.purge_fence SET purging_since = now()")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let mut tx = fx.begin().await;
    assert_eq!(
        w.upsert_person(&mut tx, &fx.person(2, "Bea")).await,
        Err(DirectoryError::Fenced)
    );
    tx.rollback().await.unwrap();
    let mut tx = fx.begin().await;
    assert_eq!(
        w.assert_identifier(&mut tx, &fx.email(p.id, EMAIL, AssertionMethod::Manual))
            .await,
        Err(DirectoryError::Fenced)
    );
    tx.rollback().await.unwrap();
    let mut tx = fx.begin().await;
    assert_eq!(
        w.mark_backfill_complete(&mut tx).await,
        Err(DirectoryError::Fenced)
    );
    tx.rollback().await.unwrap();
    let mut tx = fx.begin().await;
    w.mark_erased(&mut tx, p.id).await.unwrap();
    w.purge_entity(&mut tx, p.id).await.unwrap();
    w.purge_source(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(fx.count("SELECT count(*) FROM directory.person").await, 0);
}

#[tokio::test]
async fn upsert_is_idempotent() {
    let fx = Fx::new().await;
    let p = fx.person(1, "Ada");
    let o = fx.organization(1, "Alpha");
    let w = Fx::crm();
    let mut tx = fx.begin().await;
    w.upsert_person(&mut tx, &p).await.unwrap();
    w.upsert_organization(&mut tx, &o).await.unwrap();
    tx.commit().await.unwrap();
    let xmin = |table: &'static str, id: Uuid| {
        let fx = &fx;
        async move {
            sqlx::query_scalar::<_, String>(sqlx::AssertSqlSafe(format!(
                "SELECT xmin::text FROM directory.{table} WHERE id = $1"
            )))
            .bind(id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap()
        }
    };
    let before = (xmin("person", p.id).await, xmin("organization", o.id).await);
    let mut tx = fx.begin().await;
    w.upsert_person(&mut tx, &p).await.unwrap();
    w.upsert_organization(&mut tx, &o).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        before,
        (xmin("person", p.id).await, xmin("organization", o.id).await)
    );
    // A changed value is written, with the caller's standard columns.
    let mut changed = p.clone();
    changed.display_name = Some("Ada L.".to_owned());
    changed.standard.version = 2;
    let mut tx = fx.begin().await;
    w.upsert_person(&mut tx, &changed).await.unwrap();
    tx.commit().await.unwrap();
    let (name, version): (String, i64) =
        sqlx::query_as("SELECT display_name, version FROM directory.person WHERE id = $1")
            .bind(p.id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!((name.as_str(), version), ("Ada L.", 2));
    // Accounts return the same id for the same external key.
    let acct = wrapt_directory_api::AccountUpsert {
        project_id: None,
        namespace: "app".to_owned(),
        account_id: "acc-1".to_owned(),
        name: Some("Acc".to_owned()),
    };
    let mut tx = fx.begin().await;
    let a = w.upsert_account(&mut tx, &acct).await.unwrap();
    let b = w.upsert_account(&mut tx, &acct).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(a, b);
    let key: String = sqlx::query_scalar("SELECT external_key FROM directory.account")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(key, "app:acc-1");
}

#[tokio::test]
async fn mirror_merge_only_records() {
    let fx = Fx::new().await;
    let (loser, winner) = (fx.person(1, "Ada"), fx.person(2, "Ada B"));
    let w = Fx::crm();
    let mut tx = fx.begin().await;
    w.upsert_person(&mut tx, &loser).await.unwrap();
    w.upsert_person(&mut tx, &winner).await.unwrap();
    let merge = MergeMirror {
        id: Uuid::now_v7(),
        project_id: fx.project,
        entity: EntityKind::Person,
        from_id: loser.id,
        from_ref: None,
        into_id: winner.id,
        into_ref: None,
        snapshot: json!({"from": {"n": 1}, "into": {"n": 2}}),
        moved: json!({"emails": 1}),
        choices: json!({}),
        actor: fx.user,
        at: "2026-10-20T13:06:11Z".parse().unwrap(),
        undo_until: None,
        undone_at: None,
    };
    w.mirror_merge(&mut tx, &merge).await.unwrap();
    w.mirror_merge(&mut tx, &merge).await.unwrap();
    tx.commit().await.unwrap();
    let row = sqlx::query("SELECT status, merged_into FROM directory.person WHERE id = $1")
        .bind(loser.id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    // The record never changes an entity: the status comes from the entity's own snapshot.
    assert_eq!(
        row.get::<String, _>("status"),
        PersonStatus::Active.as_str()
    );
    assert_eq!(row.get::<Option<Uuid>, _>("merged_into"), None);
    assert_eq!(
        fx.count("SELECT count(*) FROM directory.merge_record")
            .await,
        1
    );
    let days: i64 = sqlx::query_scalar(
        "SELECT round(extract(epoch FROM undo_until - now()) / 86400)::bigint FROM directory.merge_record",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(days, 90);
}

#[tokio::test]
async fn mark_erased_drops_values() {
    let fx = Fx::new().await;
    let p = fx.person(1, "Ada");
    let o = fx.organization(1, "Alpha");
    let w = Fx::crm();
    let mut tx = fx.begin().await;
    w.upsert_person(&mut tx, &p).await.unwrap();
    w.upsert_organization(&mut tx, &o).await.unwrap();
    w.assert_identifier(&mut tx, &fx.email(p.id, EMAIL, AssertionMethod::Manual))
        .await
        .unwrap();
    w.assert_relation(&mut tx, &fx.works_at(p.id, o.id))
        .await
        .unwrap();
    w.mark_erased(&mut tx, p.id).await.unwrap();
    // Idempotent.
    w.mark_erased(&mut tx, p.id).await.unwrap();
    w.mark_erased(&mut tx, o.id).await.unwrap();
    tx.commit().await.unwrap();
    let (status, name): (String, Option<String>) =
        sqlx::query_as("SELECT status, display_name FROM directory.person WHERE id = $1")
            .bind(p.id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!((status.as_str(), name), ("erased", None));
    assert_eq!(
        fx.count("SELECT count(*) FROM directory.identifier").await,
        0
    );
    let (status, website): (String, Option<String>) =
        sqlx::query_as("SELECT status, website FROM directory.organization WHERE id = $1")
            .bind(o.id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!((status.as_str(), website), ("erased", None));
    // The organization's name is not personal text in any row that is left.
    let leaked: i64 =
        sqlx::query_scalar("SELECT count(*) FROM directory.organization WHERE name = 'Alpha'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(leaked, 0);
}

#[tokio::test]
async fn purge_source_deletes_only_that_source() {
    let fx = Fx::new().await;
    let (shared, crm_only, other_only) =
        (fx.person(1, "Ada"), fx.person(2, "Bea"), fx.person(3, "Cy"));
    let (crm, other) = (Fx::crm(), Fx::other());
    let mut tx = fx.begin().await;
    crm.upsert_person(&mut tx, &shared).await.unwrap();
    crm.upsert_person(&mut tx, &crm_only).await.unwrap();
    other.upsert_person(&mut tx, &other_only).await.unwrap();
    crm.assert_identifier(
        &mut tx,
        &fx.email(shared.id, EMAIL, AssertionMethod::Manual),
    )
    .await
    .unwrap();
    other
        .assert_identifier(
            &mut tx,
            &fx.email(shared.id, EMAIL, AssertionMethod::DomainExact),
        )
        .await
        .unwrap();
    crm.assert_identifier(
        &mut tx,
        &fx.email(crm_only.id, "bea@alpha.example", AssertionMethod::Manual),
    )
    .await
    .unwrap();
    other
        .assert_identifier(
            &mut tx,
            &fx.email(other_only.id, "cy@alpha.example", AssertionMethod::Manual),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut tx = fx.begin().await;
    crm.purge_source(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(fx.count("SELECT count(*) FROM directory.person").await, 2);
    assert_eq!(fx.sources("person", shared.id).await, ["fxdep"]);
    assert_eq!(fx.sources("person", other_only.id).await, ["fxdep"]);
    assert_eq!(
        fx.count("SELECT count(*) FROM directory.identifier_assertion WHERE source_plugin = 'crm'")
            .await,
        0
    );
    // The shared value stays with the other plugin's assertion; the crm-only one is gone.
    let values: Vec<String> =
        sqlx::query_scalar("SELECT value_norm FROM directory.identifier ORDER BY value_norm")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(values, [EMAIL, "cy@alpha.example"]);
}

#[tokio::test]
async fn purge_counts_say_what_purge_source_does() {
    let fx = Fx::new().await;
    let (shared, crm_only, other_only) =
        (fx.person(1, "Ada"), fx.person(2, "Bea"), fx.person(3, "Cy"));
    let (org_shared, org_crm) = (fx.organization(1, "Alpha"), fx.organization(2, "Beta"));
    let (crm, other) = (Fx::crm(), Fx::other());
    let mut tx = fx.begin().await;
    for p in [&shared, &crm_only] {
        crm.upsert_person(&mut tx, p).await.unwrap();
    }
    other.upsert_person(&mut tx, &shared).await.unwrap();
    other.upsert_person(&mut tx, &other_only).await.unwrap();
    for o in [&org_shared, &org_crm] {
        crm.upsert_organization(&mut tx, o).await.unwrap();
    }
    other
        .upsert_organization(&mut tx, &org_shared)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let counts = fx.reader().purge_counts(&fx.cx, "crm").await.unwrap();
    assert_eq!(
        (
            counts.people_deleted,
            counts.people_kept,
            counts.organizations_deleted,
            counts.organizations_kept
        ),
        (1, 1, 1, 1)
    );
    assert_eq!(
        counts.kept_by,
        [wrapt_directory_api::PurgeKeeper {
            plugin: "fxdep".to_owned(),
            people: 1,
            organizations: 1
        }]
    );
    // A plugin that asserts nothing has nothing to purge.
    let none = fx.reader().purge_counts(&fx.cx, "nobody").await.unwrap();
    assert_eq!(none, wrapt_directory_api::PurgeCounts::default());

    let before = (
        fx.count("SELECT count(*) FROM directory.person").await,
        fx.count("SELECT count(*) FROM directory.organization")
            .await,
    );
    let mut tx = fx.begin().await;
    crm.purge_source(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
    let after = (
        fx.count("SELECT count(*) FROM directory.person").await,
        fx.count("SELECT count(*) FROM directory.organization")
            .await,
    );
    assert_eq!(before.0 - after.0, counts.people_deleted);
    assert_eq!(before.1 - after.1, counts.organizations_deleted);
    assert_eq!(
        after.0 - 1,
        counts.people_kept,
        "the other plugin's own person stays too"
    );
    assert_eq!(after.1, counts.organizations_kept);
}

#[tokio::test]
async fn wrong_tx_type_is_an_error() {
    let fx = Fx::new().await;
    let w = Fx::crm();
    let mut not_a_tx = 5_u32;
    assert_eq!(
        w.upsert_person(&mut not_a_tx, &fx.person(1, "Ada")).await,
        Err(DirectoryError::NotATransaction)
    );
    assert_eq!(
        w.purge_source(&mut not_a_tx).await,
        Err(DirectoryError::NotATransaction)
    );
}

/// The person as its plugin's trash holds it.
fn trashed(fx: &Fx, p: &wrapt_directory_api::PersonUpsert) -> wrapt_directory_api::PersonUpsert {
    let mut t = p.clone();
    t.status = PersonStatus::Trashed;
    t.standard.deleted_at = Some(fx.cx.now());
    t
}

#[tokio::test]
async fn trash_person_keeps_a_person_another_plugin_asserts_and_trashes_the_rest() {
    let fx = Fx::new().await;
    let (shared, sole) = (fx.person(1, "Ada"), fx.person(2, "Bea"));
    let (crm, other) = (Fx::crm(), Fx::other());
    let mut tx = fx.begin().await;
    for p in [&shared, &sole] {
        crm.upsert_person(&mut tx, p).await.unwrap();
    }
    other.upsert_person(&mut tx, &shared).await.unwrap();
    for (p, email) in [(&shared, EMAIL), (&sole, "bea@alpha.example")] {
        crm.assert_identifier(&mut tx, &fx.email(p.id, email, AssertionMethod::Manual))
            .await
            .unwrap();
    }
    other
        .assert_identifier(
            &mut tx,
            &fx.email(shared.id, EMAIL, AssertionMethod::DomainExact),
        )
        .await
        .unwrap();
    crm.assert_identifier(
        &mut tx,
        &fx.email(shared.id, "ada@second.example", AssertionMethod::Manual),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let mut tx = fx.begin().await;
    assert_eq!(
        crm.trash_person(&mut tx, &trashed(&fx, &shared))
            .await
            .unwrap(),
        TrashOutcome::Kept
    );
    assert_eq!(
        crm.trash_person(&mut tx, &trashed(&fx, &sole))
            .await
            .unwrap(),
        TrashOutcome::Trashed
    );
    tx.commit().await.unwrap();

    // The person another plugin asserts stays active with that plugin only; the plugin's own
    // value is closed and the shared one stays current.
    assert_eq!(fx.sources("person", shared.id).await, ["fxdep"]);
    let status: (String, bool) =
        sqlx::query_as("SELECT status, deleted_at IS NOT NULL FROM directory.person WHERE id = $1")
            .bind(shared.id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(status, ("active".to_owned(), false));
    let current: Vec<String> = sqlx::query_scalar(
        "SELECT value_norm FROM directory.identifier WHERE entity_id = $1 AND valid_to IS NULL \
         ORDER BY 1",
    )
    .bind(shared.id)
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(current, [EMAIL]);
    // A second call changes nothing.
    let mut tx = fx.begin().await;
    assert_eq!(
        crm.trash_person(&mut tx, &trashed(&fx, &shared))
            .await
            .unwrap(),
        TrashOutcome::Kept
    );
    tx.commit().await.unwrap();

    // The person nobody else asserts is trashed, keeping the plugin and its values.
    assert_eq!(fx.sources("person", sole.id).await, ["crm"]);
    let status: (String, bool) =
        sqlx::query_as("SELECT status, deleted_at IS NOT NULL FROM directory.person WHERE id = $1")
            .bind(sole.id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(status, ("trashed".to_owned(), true));
    assert_eq!(
        fx.count(&format!(
            "SELECT count(*) FROM directory.identifier WHERE entity_id = '{}' AND valid_to IS NULL",
            sole.id
        ))
        .await,
        1
    );

    // A restore (an active upsert) brings the trashed person back.
    let mut tx = fx.begin().await;
    crm.upsert_person(&mut tx, &sole).await.unwrap();
    tx.commit().await.unwrap();
    let status: (String, bool) =
        sqlx::query_as("SELECT status, deleted_at IS NOT NULL FROM directory.person WHERE id = $1")
            .bind(sole.id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(status, ("active".to_owned(), false));
}

/// The organization with its deletion, as the plugin that deletes it writes it.
fn trashed_organization(fx: &Fx, o: &OrganizationUpsert) -> OrganizationUpsert {
    let mut gone = o.clone();
    gone.status = OrganizationStatus::Trashed;
    gone.standard.version = 2;
    gone.standard.deleted_at = Some(fx.cx.now());
    gone
}

/// A delete that meets another plugin's first statement about the organization waits for it and
/// keeps the organization.
#[tokio::test]
async fn a_delete_waits_for_a_statement_another_plugin_is_making() {
    let fx = Fx::new().await;
    let o = fx.organization(1, "Alpha");
    let mut tx = fx.begin().await;
    Fx::crm().upsert_organization(&mut tx, &o).await.unwrap();
    tx.commit().await.unwrap();

    let mut stating = fx.begin().await;
    let mut domain = fx.email(o.id, "alpha.example", AssertionMethod::DomainExact);
    domain.kind = IdentifierKind::Domain;
    Fx::other()
        .assert_identifier(&mut stating, &domain)
        .await
        .unwrap();
    let mut deleting = fx.begin().await;
    let gone = trashed_organization(&fx, &o);
    let delete = tokio::spawn(async move {
        let outcome = Fx::crm().trash_organization(&mut deleting, &gone).await;
        deleting.commit().await.unwrap();
        outcome
    });
    assert!(
        fx.lock_waited("transactionid").await,
        "the delete waits for the row"
    );
    stating.commit().await.unwrap();
    assert_eq!(delete.await.unwrap().unwrap(), TrashOutcome::Kept);
    assert_eq!(fx.sources("organization", o.id).await, ["fxdep"]);
}

/// A plugin that holds an organization in its trash says nothing about it until it restores it:
/// neither a repeated delete nor a person who works there brings it back as a source.
#[tokio::test]
async fn a_plugin_says_nothing_about_an_organization_in_its_trash() {
    let fx = Fx::new().await;
    let (o, p) = (fx.organization(1, "Alpha"), fx.person(2, "Ada"));
    let (crm, other) = (Fx::crm(), Fx::other());
    let mut tx = fx.begin().await;
    crm.upsert_organization(&mut tx, &o).await.unwrap();
    crm.upsert_person(&mut tx, &p).await.unwrap();
    other.upsert_organization(&mut tx, &o).await.unwrap();
    crm.assert_relation(&mut tx, &fx.works_at(p.id, o.id))
        .await
        .unwrap();
    let gone = trashed_organization(&fx, &o);
    for _ in 0..2 {
        assert_eq!(
            crm.trash_organization(&mut tx, &gone).await.unwrap(),
            TrashOutcome::Kept
        );
        crm.sync_relations(
            &mut tx,
            p.id,
            RelationKind::WorksAt,
            &[fx.works_at(p.id, o.id)],
        )
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
    let works = "SELECT count(*) FROM directory.relation WHERE valid_to IS NULL";
    assert_eq!(fx.sources("organization", o.id).await, ["fxdep"]);
    assert_eq!(fx.count(works).await, 0);
    // The other plugin is free to say it.
    let mut tx = fx.begin().await;
    other
        .assert_relation(&mut tx, &fx.works_at(p.id, o.id))
        .await
        .unwrap();
    crm.upsert_organization(&mut tx, &o).await.unwrap();
    crm.assert_relation(&mut tx, &fx.works_at(p.id, o.id))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(fx.sources("organization", o.id).await, ["crm", "fxdep"]);
    assert_eq!(fx.count(works).await, 1);
}

#[tokio::test]
async fn present_entities_and_sourced_among_answer_for_the_ids_the_directory_holds() {
    let fx = Fx::new().await;
    let (a, b) = (fx.person(1, "Ada"), fx.person(2, "Bea"));
    let (crm, other) = (Fx::crm(), Fx::other());
    let mut tx = fx.begin().await;
    crm.upsert_person(&mut tx, &a).await.unwrap();
    other.upsert_person(&mut tx, &b).await.unwrap();
    let ghost = Uuid::now_v7();
    let mut present = crm
        .present_entities(&mut tx, &[a.id, b.id, ghost])
        .await
        .unwrap();
    present.sort();
    let mut want = vec![a.id, b.id];
    want.sort();
    assert_eq!(present, want);
    tx.commit().await.unwrap();

    let reader = fx.reader();
    use wrapt_directory_api::DirectoryReads;
    assert_eq!(
        reader
            .sourced_among(&fx.cx, "crm", &[a.id, b.id, ghost])
            .await
            .unwrap(),
        [a.id]
    );
    assert!(reader.has_source(&fx.cx, "fxdep").await.unwrap());
    assert!(!reader.has_source(&fx.cx, "nobody").await.unwrap());
}

async fn forced_upsert(table: &str, sqlstate: &str) -> Result<(), DirectoryError> {
    let fx = Fx::new().await;
    wrapt_testkit::faults::raise_once(fx.test.admin(), table, sqlstate)
        .await
        .unwrap();
    let mut tx = fx.begin().await;
    let p = fx.person(1, "Ada");
    let out = Fx::crm().upsert_person(&mut tx, &p).await.map(|_| ());
    if out.is_ok() {
        tx.commit().await.unwrap();
    }
    out
}

#[tokio::test]
async fn a_forced_deadlock_in_a_write_is_transient() {
    let error = forced_upsert("directory.person", "40P01")
        .await
        .unwrap_err();
    assert_eq!(error, DirectoryError::Transient("40P01".to_owned()));
    assert!(error.is_transient() && error.aborts_transaction());
}

#[tokio::test]
async fn a_serialization_failure_in_a_write_is_transient() {
    let fx = Fx::new().await;
    wrapt_testkit::faults::raise_once(fx.test.admin(), "directory.identifier", "40001")
        .await
        .unwrap();
    let p = fx.person(1, "Ada");
    let mut tx = fx.begin().await;
    Fx::crm().upsert_person(&mut tx, &p).await.unwrap();
    let error = Fx::crm()
        .assert_identifier(&mut tx, &fx.email(p.id, EMAIL, AssertionMethod::Manual))
        .await
        .unwrap_err();
    assert_eq!(error, DirectoryError::Transient("40001".to_owned()));
    assert!(error.is_transient() && error.aborts_transaction());
}

#[tokio::test]
async fn another_database_error_stays_internal() {
    let error = forced_upsert("directory.person", "XX000")
        .await
        .unwrap_err();
    assert!(matches!(error, DirectoryError::Internal(_)), "{error:?}");
    assert!(!error.is_transient());
}
