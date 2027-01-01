//! What other plugins add to people, organizations and accounts (ADR-0126 section 7): their
//! fields and their identifiers, through the writer's handle, against a real database.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use std::collections::BTreeMap;

use serde_json::{Value, json};
use support::{CALLER, Fx};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::principal::DataClass;
use wrapt_db::{Delegation, Tx};
use wrapt_directory::DirectoryWriter;
use wrapt_directory_api::{
    AccountUpsert, AssertRelation, AssertionMethod, DirectoryError, DirectoryReads,
    DirectoryWrites, OrganizationStatus, PersonStatus, PlaceIdentifier, RelationKind, TrashOutcome,
};
use wrapt_events::Events;
use wrapt_plugin_sdk::directory::ProvidesDirectory;
use wrapt_privacy_api::{
    Cutoffs, LegalHolds, PrivacyCtx, PrivacyHandler, SubjectIdentifiers, SubjectKind,
};
use wrapt_testkit::manual_clock;

const USER: &str = "fxdep.user";
const TENANT: &str = "fxdep.tenant";

/// The plugin `fxdep` with two identifier kinds and four fields.
fn plugin() -> DirectoryWriter {
    let provides: ProvidesDirectory = serde_json::from_value(json!({
        "identifier_kinds": [
            {"kind": USER, "entity": "person", "label": "Sample user", "format": "<space>:<user>",
             "data_class": "analytics.pii"},
            {"kind": TENANT, "entity": "account", "label": "Sample account", "format": "<space>:<account>"},
        ],
        "attributes": [
            {"key": "fxdep.score", "entity": "person", "label": "Score", "type": "number",
             "options": {"integer": true, "min": 0, "max": 100}},
            {"key": "fxdep.stage", "entity": "person", "label": "Stage", "type": "select",
             "options": {"choices": ["new", "won"]}, "data_class": "revenue"},
            {"key": "fxdep.size", "entity": "organization", "label": "Size", "type": "number"},
            {"key": "fxdep.tier", "entity": "account", "label": "Tier", "type": "text"},
        ],
    }))
    .unwrap();
    DirectoryWriter::new(Delegation::issue(
        "fxdep",
        [CALLER],
        wrapt_directory::SCHEMA,
    ))
    .with_declared(provides)
}

fn values(v: Value) -> BTreeMap<String, Value> {
    serde_json::from_value(v).unwrap()
}

fn place(kind: &str, value: &str, from: Option<Uuid>, to: Option<Uuid>) -> PlaceIdentifier {
    PlaceIdentifier {
        kind: kind.to_owned(),
        value: value.to_owned(),
        from,
        to,
        method: AssertionMethod::EmailExact,
        confidence: None,
    }
}

/// A person the CRM holds.
async fn person(fx: &Fx, number: i64, name: &str) -> Uuid {
    let p = fx.person(number, name);
    let mut tx = fx.begin().await;
    Fx::crm().upsert_person(&mut tx, &p).await.unwrap();
    tx.commit().await.unwrap();
    p.id
}

async fn write(fx: &Fx, entity: Uuid, v: Value) -> Result<bool, DirectoryError> {
    let mut tx = fx.begin().await;
    let out = plugin().write_attributes(&mut tx, entity, &values(v)).await;
    tx.commit().await.unwrap();
    out
}

async fn put(fx: &Fx, items: &[PlaceIdentifier]) -> Result<u64, DirectoryError> {
    let mut tx = fx.begin().await;
    let out = plugin().place_identifiers(&mut tx, items).await;
    tx.commit().await.unwrap();
    out
}

/// `(value, current)` of the plugin's identifiers on `entity`, in value order.
async fn held(fx: &Fx, entity: Uuid) -> Vec<(String, bool)> {
    sqlx::query_as(
        "SELECT value_norm, valid_to IS NULL FROM directory.identifier \
         WHERE entity_id = $1 AND kind LIKE 'fxdep.%' ORDER BY value_norm, valid_from",
    )
    .bind(entity)
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

fn invalid(e: &DirectoryError) -> &str {
    match e {
        DirectoryError::Invalid(text) => text,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_field_of_the_wrong_type_is_refused() {
    let fx = Fx::new().await;
    let p = person(&fx, 1, "Ada").await;
    for bad in [
        json!({"fxdep.score": "secret-text"}),
        json!({"fxdep.score": 7.5}),
        json!({"fxdep.score": 101}),
        json!({"fxdep.stage": "secret-text"}),
        // One wrong field refuses the whole call.
        json!({"fxdep.score": 5, "fxdep.stage": 5}),
    ] {
        let e = write(&fx, p, bad.clone()).await.unwrap_err();
        let text = invalid(&e);
        assert!(text.contains("fxdep.s"), "names the field: {bad}: {text}");
        assert!(!text.contains("secret-text"), "never a value: {text}");
    }
    assert_eq!(
        fx.count("SELECT count(*) FROM directory.attribute").await,
        0
    );
    assert_eq!(fx.sources("person", p).await, ["crm"]);
}

#[tokio::test]
async fn a_key_of_another_namespace_or_record_type_is_refused() {
    let fx = Fx::new().await;
    let p = person(&fx, 1, "Ada").await;
    for (bad, key) in [
        // Another plugin's, one the manifest does not declare, a core name, and two fields the
        // manifest declares for another type of record.
        (json!({"crm.score": 5}), "crm.score"),
        (json!({"fxdep.unknown": 5}), "fxdep.unknown"),
        (json!({"score": 5}), "score"),
        (json!({"fxdep.size": 5}), "fxdep.size"),
        (json!({"fxdep.tier": null}), "fxdep.tier"),
    ] {
        let e = write(&fx, p, bad).await.unwrap_err();
        assert!(invalid(&e).contains(key), "{key}: {e}");
    }
    for bad in [
        place("crm.user", "eu:u1", None, Some(p)),
        place("email", "eu:u1", None, Some(p)),
        place("fxdep.unknown", "eu:u1", None, Some(p)),
        place(USER, "u1", None, Some(p)),
        place(USER, "", None, Some(p)),
        place(USER, &format!("eu:{}", "u".repeat(500)), None, Some(p)),
    ] {
        let e = put(&fx, std::slice::from_ref(&bad)).await.unwrap_err();
        assert!(!invalid(&e).contains("uuu"), "never a value: {e}");
    }
    // A writer with no declaration declares nothing.
    let mut tx = fx.begin().await;
    let e = Fx::other()
        .write_attributes(&mut tx, p, &values(json!({"fxdep.score": 5})))
        .await
        .unwrap_err();
    assert!(invalid(&e).contains("fxdep.score"));
    tx.rollback().await.unwrap();
    assert_eq!(
        fx.count("SELECT count(*) FROM directory.attribute").await,
        0
    );
    assert_eq!(
        fx.count("SELECT count(*) FROM directory.identifier").await,
        0
    );
}

#[tokio::test]
async fn a_field_is_set_replaced_and_removed() {
    let fx = Fx::new().await;
    let p = person(&fx, 1, "Ada").await;
    assert!(
        write(&fx, p, json!({"fxdep.score": 5, "fxdep.stage": "new"}))
            .await
            .unwrap()
    );
    // The same values change nothing; a call with one key leaves the other.
    assert!(!write(&fx, p, json!({"fxdep.score": 5})).await.unwrap());
    assert!(write(&fx, p, json!({"fxdep.score": 9})).await.unwrap());
    let rows: Vec<(String, Value, String, String, Option<String>)> = sqlx::query_as(
        "SELECT key, value, source_plugin, method, data_class FROM directory.attribute \
         WHERE entity_id = $1 AND valid_to IS NULL ORDER BY key",
    )
    .bind(p)
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        rows,
        [
            (
                "fxdep.score".into(),
                json!(9),
                "fxdep".into(),
                "plugin".into(),
                None
            ),
            (
                "fxdep.stage".into(),
                json!("new"),
                "fxdep".into(),
                "plugin".into(),
                Some("revenue".into())
            ),
        ]
    );
    assert_eq!(fx.sources("person", p).await, ["crm", "fxdep"]);
    // Removing the last one leaves nothing of the plugin on the record.
    assert!(
        write(&fx, p, json!({"fxdep.score": null, "fxdep.stage": null}))
            .await
            .unwrap()
    );
    assert!(!write(&fx, p, json!({"fxdep.score": null})).await.unwrap());
    assert_eq!(
        fx.count("SELECT count(*) FROM directory.attribute").await,
        0
    );
    assert_eq!(fx.sources("person", p).await, ["crm"]);
}

#[tokio::test]
async fn an_organization_and_an_account_take_their_own_fields() {
    let fx = Fx::new().await;
    let o = fx.organization(1, "Alpha");
    let mut tx = fx.begin().await;
    Fx::crm().upsert_organization(&mut tx, &o).await.unwrap();
    let account = Fx::crm()
        .upsert_account(
            &mut tx,
            &AccountUpsert {
                namespace: "eu".into(),
                account_id: "t1".into(),
                name: None,
                // The CRM's product accounts have none: an account is of the project of the
                // organization it is billed as.
                project_id: None,
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        put(&fx, &[place(TENANT, "eu:t1", None, Some(account))]).await,
        Ok(0),
        "nobody's account has no project"
    );
    let billed = AssertRelation {
        project_id: fx.project,
        kind: RelationKind::BilledAs,
        from_id: o.id,
        to_id: account,
        method: AssertionMethod::Manual,
        confidence: None,
        evidence: json!({}),
        data_class: None,
        valid_from: None,
    };
    let mut tx = fx.begin().await;
    Fx::crm().assert_relation(&mut tx, &billed).await.unwrap();
    tx.commit().await.unwrap();
    assert!(write(&fx, o.id, json!({"fxdep.size": 12.5})).await.unwrap());
    assert!(
        write(&fx, account, json!({"fxdep.tier": "gold"}))
            .await
            .unwrap()
    );
    assert_eq!(
        write(&fx, Uuid::now_v7(), json!({"fxdep.tier": "gold"})).await,
        Err(DirectoryError::NotFound)
    );
    assert_eq!(
        put(&fx, &[place(TENANT, "eu:t1", None, Some(account))]).await,
        Ok(1)
    );
    // The kind is for accounts: an organization or a person takes nothing.
    assert_eq!(
        put(&fx, &[place(TENANT, "eu:t2", None, Some(o.id))]).await,
        Ok(0)
    );
    assert_eq!(held(&fx, account).await, [("eu:t1".to_owned(), true)]);
}

#[tokio::test]
async fn an_identifier_follows_its_record() {
    let fx = Fx::new().await;
    let (a, b) = (person(&fx, 1, "Ada").await, person(&fx, 2, "Bea").await);
    assert_eq!(
        put(&fx, &[place(USER, "eu:u1", None, Some(a))]).await,
        Ok(1)
    );
    // Again: nothing moves.
    assert_eq!(
        put(&fx, &[place(USER, "eu:u1", None, Some(a))]).await,
        Ok(0)
    );
    assert_eq!(
        put(&fx, &[place(USER, "eu:u1", Some(a), Some(a))]).await,
        Ok(0)
    );
    let class: Option<String> =
        sqlx::query_scalar("SELECT data_class FROM directory.identifier_assertion")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(
        class.as_deref(),
        Some("analytics.pii"),
        "the declared class"
    );
    // To another record, whether or not the plugin names the old one.
    assert_eq!(
        put(&fx, &[place(USER, "eu:u1", None, Some(b))]).await,
        Ok(1)
    );
    assert_eq!(held(&fx, a).await, [("eu:u1".to_owned(), false)]);
    assert_eq!(held(&fx, b).await, [("eu:u1".to_owned(), true)]);
    assert_eq!(fx.sources("person", a).await, ["crm"]);
    assert_eq!(fx.sources("person", b).await, ["crm", "fxdep"]);
    assert_eq!(
        fx.count("SELECT count(*) FROM directory.decision").await,
        0,
        "a plugin's own value is never a conflict"
    );
    // To nobody.
    assert_eq!(
        put(&fx, &[place(USER, "eu:u1", Some(b), None)]).await,
        Ok(1)
    );
    assert_eq!(
        put(&fx, &[place(USER, "eu:u1", Some(b), None)]).await,
        Ok(0)
    );
    assert_eq!(held(&fx, b).await, [("eu:u1".to_owned(), false)]);
    // A stale "from" takes nothing from the record that holds the value now.
    put(&fx, &[place(USER, "eu:u2", None, Some(b))])
        .await
        .unwrap();
    assert_eq!(
        put(&fx, &[place(USER, "eu:u2", Some(a), None)]).await,
        Ok(0)
    );
    assert_eq!(held(&fx, b).await.last(), Some(&("eu:u2".to_owned(), true)));
}

/// Only the plugin asserts its value, so what it says now is what stands: a value a person set by
/// hand and a rule finds later says so. The back-fill that says the same again changes nothing,
/// not even who said it first.
#[tokio::test]
async fn placing_a_value_again_adds_an_assertion_when_it_is_known_differently() {
    let fx = Fx::new().await;
    let a = person(&fx, 1, "Ada").await;
    let by = |method: AssertionMethod, confidence: Option<f32>| PlaceIdentifier {
        method,
        confidence,
        ..place(USER, "eu:u1", None, Some(a))
    };
    let known = async || -> (String, Option<f32>, Option<Uuid>, i64) {
        sqlx::query_as(
            "SELECT method, confidence, asserted_by, (SELECT count(*) FROM \
             directory.identifier_assertion) FROM directory.identifier_assertion \
             WHERE valid_to IS NULL",
        )
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
    };
    put(&fx, &[by(AssertionMethod::Manual, Some(1.0))])
        .await
        .unwrap();
    let first = known().await;
    assert_eq!(first, ("manual".to_owned(), Some(1.0), Some(fx.user), 1));

    let system = Ctx::system("fxdep.backfill", manual_clock());
    let mut tx = Tx::begin(fx.test.db(), CALLER, &system).await.unwrap();
    let moved = plugin()
        .place_identifiers(&mut tx, &[by(AssertionMethod::Manual, Some(1.0))])
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!((moved, known().await), (0, first));

    assert_eq!(
        put(&fx, &[by(AssertionMethod::EmailExact, Some(0.8))]).await,
        Ok(0)
    );
    assert_eq!(
        known().await,
        ("email_exact".to_owned(), Some(0.8), Some(fx.user), 2),
        "the first assertion ended and stays as history"
    );
    put(&fx, &[by(AssertionMethod::EmailExact, Some(0.8))])
        .await
        .unwrap();
    assert_eq!(known().await.3, 2, "the same again adds nothing");
    assert_eq!(held(&fx, a).await, [("eu:u1".to_owned(), true)]);
}

#[tokio::test]
async fn a_merged_record_stands_for_its_survivor_and_a_gone_one_takes_nothing() {
    let fx = Fx::new().await;
    let keep = fx.person(1, "Ada");
    let mut merged = fx.person(2, "Ada L.");
    merged.status = PersonStatus::Merged;
    merged.merged_into = Some(keep.id);
    let mut older = fx.person(3, "A. L.");
    older.status = PersonStatus::Merged;
    older.merged_into = Some(merged.id);
    let mut erased = fx.person(4, "Bea");
    erased.status = PersonStatus::Erased;
    erased.display_name = None;
    let mut trashed = fx.person(5, "Cid");
    trashed.status = PersonStatus::Trashed;
    trashed.standard.deleted_at = Some(trashed.standard.created_at);
    let mut org = fx.organization(1, "Alpha");
    org.status = OrganizationStatus::Hidden;
    let mut tx = fx.begin().await;
    for p in [&keep, &merged, &older, &erased, &trashed] {
        Fx::crm().upsert_person(&mut tx, p).await.unwrap();
    }
    Fx::crm().upsert_organization(&mut tx, &org).await.unwrap();
    tx.commit().await.unwrap();

    assert_eq!(
        put(&fx, &[place(USER, "eu:u1", None, Some(older.id))]).await,
        Ok(1)
    );
    assert_eq!(held(&fx, keep.id).await, [("eu:u1".to_owned(), true)]);
    for gone in [erased.id, trashed.id, Uuid::now_v7()] {
        assert_eq!(
            put(&fx, &[place(USER, "eu:u2", None, Some(gone))]).await,
            Ok(0)
        );
        let e = write(&fx, gone, json!({"fxdep.score": 5}))
            .await
            .unwrap_err();
        assert_eq!(e, DirectoryError::NotFound);
    }
    assert!(write(&fx, org.id, json!({"fxdep.size": 1})).await.unwrap());
    assert_eq!(
        put(&fx, &[place(USER, "eu:u1", Some(merged.id), None)]).await,
        Ok(1)
    );
    assert_eq!(held(&fx, keep.id).await, [("eu:u1".to_owned(), false)]);
}

#[tokio::test]
async fn a_plugin_lists_and_forgets_its_values() {
    let fx = Fx::new().await;
    let (a, b) = (person(&fx, 1, "Ada").await, person(&fx, 2, "Bea").await);
    let mut tx = fx.begin().await;
    Fx::crm()
        .assert_identifier(
            &mut tx,
            &fx.email(a, "ada@alpha.example", AssertionMethod::Manual),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    put(
        &fx,
        &[
            place(USER, "eu:u1", None, Some(a)),
            place(USER, "eu:u2", None, Some(a)),
            place(USER, "eu:u1", None, Some(b)),
        ],
    )
    .await
    .unwrap();

    let mut tx = fx.begin().await;
    let w = plugin();
    let all = w.identified_after(&mut tx, USER, None, 10).await.unwrap();
    let mut seen: Vec<(Uuid, Vec<String>, Vec<String>)> = all
        .iter()
        .map(|e| (e.id, e.emails.clone(), e.values.clone()))
        .collect();
    seen.sort();
    let mut want = vec![
        (
            a,
            vec!["ada@alpha.example".to_owned()],
            vec!["eu:u2".to_owned()],
        ),
        (b, vec![], vec!["eu:u1".to_owned()]),
    ];
    want.sort();
    assert_eq!(seen, want);
    let first = w.identified_after(&mut tx, USER, None, 1).await.unwrap();
    let rest = w
        .identified_after(&mut tx, USER, Some(first[0].id), 10)
        .await
        .unwrap();
    assert_eq!((first.len(), rest.len()), (1, 1));
    assert!(
        w.identified_after(&mut tx, "crm.user", None, 1)
            .await
            .is_err()
    );

    // The value that moved is listed once; forgetting it takes its history on both records.
    let values = w
        .identifier_values_after(&mut tx, USER, None, 10)
        .await
        .unwrap();
    assert_eq!(values, ["eu:u1", "eu:u2"]);
    assert_eq!(
        w.identifier_values_after(&mut tx, USER, Some("eu:u1"), 10)
            .await
            .unwrap(),
        ["eu:u2"]
    );
    w.forget_identifiers(&mut tx, USER, &["eu:u1".to_owned()])
        .await
        .unwrap();
    assert!(
        w.forget_identifiers(&mut tx, "email", &["ada@alpha.example".to_owned()])
            .await
            .is_err()
    );
    tx.commit().await.unwrap();
    assert_eq!(held(&fx, a).await, [("eu:u2".to_owned(), true)]);
    assert_eq!(held(&fx, b).await, []);
    assert_eq!(fx.sources("person", b).await, ["crm"]);
}

/// A person stays while any plugin asserts something about them: an identifier or a field a plugin
/// added counts like an address. What the deleting plugin asserted goes.
#[tokio::test]
async fn a_deleted_person_stays_while_another_plugin_identifies_or_describes_them() {
    let fx = Fx::new().await;
    let (user, field, alone) = (fx.person(1, "Ada"), fx.person(2, "Bea"), fx.person(3, "Cy"));
    let mut tx = fx.begin().await;
    for (p, email) in [
        (&user, "ada@alpha.example"),
        (&field, "bea@alpha.example"),
        (&alone, "cy@alpha.example"),
    ] {
        Fx::crm().upsert_person(&mut tx, p).await.unwrap();
        Fx::crm()
            .assert_identifier(&mut tx, &fx.email(p.id, email, AssertionMethod::Form))
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    // The third person had both once; the plugin says nothing about them now.
    for (value, p) in [("eu:u1", &user), ("eu:u3", &alone)] {
        put(&fx, &[place(USER, value, None, Some(p.id))])
            .await
            .unwrap();
    }
    for p in [&field, &alone] {
        write(&fx, p.id, json!({"fxdep.score": 5})).await.unwrap();
    }
    put(&fx, &[place(USER, "eu:u3", Some(alone.id), None)])
        .await
        .unwrap();
    write(&fx, alone.id, json!({"fxdep.score": null}))
        .await
        .unwrap();

    // The preview of removing the CRM counts them the same way.
    let counts = fx.reader().purge_counts(&fx.cx, "crm").await.unwrap();
    assert_eq!((counts.people_kept, counts.people_deleted), (2, 1));

    let mut outcomes = Vec::new();
    let mut tx = fx.begin().await;
    for p in [&user, &field, &alone] {
        let mut deleted = p.clone();
        deleted.status = PersonStatus::Trashed;
        deleted.standard.deleted_at = Some(fx.cx.now());
        outcomes.push(Fx::crm().trash_person(&mut tx, &deleted).await.unwrap());
    }
    tx.commit().await.unwrap();
    assert_eq!(
        outcomes,
        [
            TrashOutcome::Kept,
            TrashOutcome::Kept,
            TrashOutcome::Trashed
        ]
    );
    assert_eq!(held(&fx, user.id).await, [("eu:u1".to_owned(), true)]);
    for p in [&user, &field] {
        assert_eq!(fx.sources("person", p.id).await, ["fxdep"]);
    }
    let emails: Vec<String> = sqlx::query_scalar(
        "SELECT value_norm FROM directory.identifier WHERE kind = 'email' AND valid_to IS NULL",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(emails, ["cy@alpha.example"], "only the trash keeps a value");

    // Neither the trash rule nor the CRM's own purge takes the two people.
    let past: wrapt_core::Timestamp = "2027-06-01T00:00:00Z".parse().unwrap();
    let cx = PrivacyCtx::system(
        "directory",
        fx.cx.clock().clone(),
        LegalHolds::default(),
        None,
    );
    wrapt_directory::DirectoryPrivacyHandler::new(fx.test.db().clone())
        .expire(
            &cx,
            &Cutoffs {
                now: past,
                before: [("directory.person_trash".to_owned(), past)].into(),
                holds: LegalHolds::default(),
            },
        )
        .await
        .unwrap();
    let left = || async {
        sqlx::query_scalar::<_, Uuid>("SELECT id FROM directory.person ORDER BY number")
            .fetch_all(fx.test.admin())
            .await
            .unwrap()
    };
    assert_eq!(left().await, [user.id, field.id]);
    let mut tx = fx.begin().await;
    Fx::crm().purge_source(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(left().await, [user.id, field.id]);
}

#[tokio::test]
async fn a_purge_and_an_erasure_take_what_the_plugin_added() {
    let fx = Fx::new().await;
    let (a, b) = (person(&fx, 1, "Ada").await, person(&fx, 2, "Bea").await);
    put(
        &fx,
        &[
            place(USER, "eu:u1", None, Some(a)),
            place(USER, "eu:u2", None, Some(b)),
        ],
    )
    .await
    .unwrap();
    write(&fx, a, json!({"fxdep.score": 5})).await.unwrap();
    write(&fx, b, json!({"fxdep.score": 6})).await.unwrap();
    let mut tx = fx.begin().await;
    Fx::crm().mark_erased(&mut tx, a).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(held(&fx, a).await, []);
    assert_eq!(
        fx.count("SELECT count(*) FROM directory.attribute").await,
        1
    );
    let mut tx = fx.begin().await;
    plugin().purge_source(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        fx.count("SELECT count(*) FROM directory.attribute").await,
        0
    );
    assert_eq!(
        fx.count("SELECT count(*) FROM directory.identifier").await,
        0
    );
    assert_eq!(
        fx.sources("person", b).await,
        ["crm"],
        "the CRM still holds it"
    );
}

/// The committed assertions of the plugin and the committed `directory.identifier.asserted` events.
async fn asserted_and_announced(fx: &Fx) -> (i64, i64) {
    (
        fx.count(
            "SELECT count(*) FROM directory.identifier_assertion WHERE source_plugin = 'fxdep'",
        )
        .await,
        fx.count("SELECT count(*) FROM events.outbox WHERE type = 'directory.identifier.asserted'")
            .await,
    )
}

fn events() -> Events {
    Events::builder()
        .module(wrapt_directory::module_events())
        .build()
        .unwrap()
}

/// A batch with a refused value writes nothing at all, so the caller that then places the values
/// one by one in the same transaction gets an event for each.
#[tokio::test]
async fn a_refused_batch_leaves_no_identifier_without_its_event() {
    let fx = Fx::new().await;
    let (a, b) = (person(&fx, 1, "Ada").await, person(&fx, 2, "Bea").await);
    let w = plugin().with_events(events());
    let batch = [
        place(USER, "eu:u1", None, Some(a)),
        place(USER, "eu:u2", None, Some(b)),
        place(USER, "no-colon", None, Some(b)),
    ];
    let mut tx = fx.begin().await;
    let e = w.place_identifiers(&mut tx, &batch).await.unwrap_err();
    invalid(&e);
    let mut placed = Vec::new();
    for item in &batch {
        placed.push(
            w.place_identifiers(&mut tx, std::slice::from_ref(item))
                .await
                .ok(),
        );
    }
    tx.commit().await.unwrap();
    assert_eq!(placed, [Some(1), Some(1), None]);
    assert_eq!(asserted_and_announced(&fx).await, (2, 2));
}

/// A call that fails after it wrote takes back all of it, whatever the caller does next: here the
/// event cannot be written, and then the database refuses the second value.
#[tokio::test]
async fn a_failed_call_leaves_nothing_behind() {
    let fx = Fx::new().await;
    let (a, b) = (person(&fx, 1, "Ada").await, person(&fx, 2, "Bea").await);
    put(&fx, &[place(USER, "eu:u0", None, Some(a))])
        .await
        .unwrap();
    for sql in [
        "CREATE FUNCTION directory.refuse() RETURNS trigger LANGUAGE plpgsql AS \
         $$ BEGIN RAISE EXCEPTION 'refused'; END $$",
        "CREATE TRIGGER refuse BEFORE INSERT ON events.outbox FOR EACH ROW \
         EXECUTE FUNCTION directory.refuse()",
    ] {
        sqlx::query(sql).execute(fx.test.admin()).await.unwrap();
    }
    let mute = plugin().with_events(events());
    let mut tx = fx.begin().await;
    let placed = mute
        .place_identifiers(&mut tx, &[place(USER, "eu:u1", None, Some(b))])
        .await;
    let forgotten = mute
        .forget_identifiers(&mut tx, USER, &["eu:u0".to_owned()])
        .await;
    let written = mute
        .write_attributes(&mut tx, b, &values(json!({"fxdep.score": 5})))
        .await;
    assert!(placed.is_err() && forgotten.is_err() && written.is_err());
    // The caller's own write is not lost with them.
    Fx::crm()
        .upsert_person(&mut tx, &fx.person(3, "Cy"))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(held(&fx, a).await, [("eu:u0".to_owned(), true)]);
    assert_eq!(held(&fx, b).await, []);
    assert_eq!(
        fx.count("SELECT count(*) FROM directory.attribute").await,
        0
    );
    assert_eq!(fx.sources("person", b).await, ["crm"]);
    assert_eq!(fx.count("SELECT count(*) FROM directory.person").await, 3);

    for sql in [
        "DROP TRIGGER refuse ON events.outbox",
        "CREATE TRIGGER refuse BEFORE INSERT ON directory.identifier FOR EACH ROW \
         WHEN (NEW.value_norm = 'eu:u9') EXECUTE FUNCTION directory.refuse()",
    ] {
        sqlx::query(sql).execute(fx.test.admin()).await.unwrap();
    }
    let mut tx = fx.begin().await;
    let e = plugin()
        .with_events(events())
        .place_identifiers(
            &mut tx,
            &[
                place(USER, "eu:u8", None, Some(b)),
                place(USER, "eu:u9", None, Some(b)),
            ],
        )
        .await
        .unwrap_err();
    assert!(e.aborts_transaction(), "{e:?}");
    let _ = tx.commit().await;
    assert_eq!(asserted_and_announced(&fx).await, (1, 0), "only the first");
}

/// A plugin that runs as its own service has no privacy handler, so a person's export holds the
/// values it added, and only a reader with their data class sees them.
#[tokio::test]
async fn an_export_holds_the_values_a_plugin_added() {
    let fx = Fx::new().await;
    let p = person(&fx, 1, "Ada").await;
    write(&fx, p, json!({"fxdep.score": 5, "fxdep.stage": "won"}))
        .await
        .unwrap();
    put(&fx, &[place(USER, "eu:u1", None, Some(p))])
        .await
        .unwrap();
    let mut subject = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    subject.person_refs = vec!["P-1".to_owned()];
    let cx = PrivacyCtx::system(
        "directory",
        fx.cx.clock().clone(),
        LegalHolds::default(),
        None,
    );
    let bundle = wrapt_directory::DirectoryPrivacyHandler::new(fx.test.db().clone())
        .export(&cx, &subject)
        .await
        .unwrap();
    let rows = |store: &str| -> Vec<(Value, Vec<DataClass>)> {
        let section = bundle.sections.iter().find(|s| s.store == store).unwrap();
        section
            .rows
            .iter()
            .map(|r| (r.data["value"].clone(), r.acl.clone().unwrap().data_classes))
            .collect()
    };
    assert_eq!(
        rows("directory.attribute"),
        [
            (json!(5), vec![DataClass::CrmPii]),
            (json!("won"), vec![DataClass::CrmPii, DataClass::Revenue]),
        ]
    );
    assert_eq!(
        rows("directory.identifier"),
        [(
            json!("eu:u1"),
            vec![DataClass::CrmPii, DataClass::AnalyticsPii]
        )]
    );
}
