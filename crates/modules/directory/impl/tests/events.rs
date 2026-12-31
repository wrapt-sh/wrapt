//! The Directory's own events and its graph registration (DR5b, ADR-0126 sections 2 and 12):
//! `directory.*` payloads carry ids, references, kinds and sources and never a name, an email, a
//! domain or any other value; they are written in the writer's own transaction (a rolled-back
//! write leaves none); `register_entity` registers the entity with the graph as the Directory's.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use serde_json::{Value, json};
use sqlx::Row;
use support::Fx;
use uuid::Uuid;
use wrapt_directory::DirectoryWriter;
use wrapt_directory_api::{
    AssertionMethod, DirectoryError, DirectoryWrites, EntityKind, IdentifierKind, RegisterEntity,
    RetractIdentifier, Visibility,
};
use wrapt_events::Events;
use wrapt_graph::{Graph, GraphRegistry};

/// Recognisable values that must never appear in an event.
const NAME: &str = "Zelda Fixturename";
const EMAIL: &str = "zelda@fixture-values.example";
const ORG: &str = "Fixture Values Works";
const SITE: &str = "https://fixture-values-works.example";
const DOMAIN: &str = "fixture-values-works.example";

struct Wired {
    fx: Fx,
    writer: DirectoryWriter,
    events: Events,
}

async fn wired() -> Wired {
    let fx = Fx::new().await;
    let events = Events::builder()
        .module(wrapt_directory::module_events())
        .build()
        .unwrap();
    let graph = Graph::new(
        GraphRegistry::builder()
            .module(wrapt_directory::module_graph())
            .build()
            .unwrap(),
    );
    // The prefix rows a server's start-up writes.
    graph.sync_registry(fx.test.db(), &fx.cx).await.unwrap();
    let writer = Fx::crm().with_graph(graph).with_events(events.clone());
    Wired { fx, writer, events }
}

fn register(id: Uuid, kind: EntityKind, title: &str, project: Uuid) -> RegisterEntity {
    RegisterEntity {
        id,
        kind,
        title: title.to_owned(),
        chip_state: Some("active".to_owned()),
        project_id: Some(project),
        visibility: Visibility::Org,
        acl_principals: Vec::new(),
        data_class: None,
    }
}

async fn outbox(fx: &Fx) -> Vec<(String, Value, String, String)> {
    sqlx::query(
        "SELECT type, payload, module, subject_ref FROM events.outbox WHERE type LIKE 'directory.%' \
         ORDER BY occurred_at, id",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get("type"), r.get("payload"), r.get("module"), r.get("subject_ref")))
    .collect()
}

#[test]
fn the_catalog_has_the_directory_events_at_version_one_and_none_is_activity() {
    let events = Events::builder()
        .module(wrapt_directory::module_events())
        .build()
        .unwrap();
    let mut names: Vec<String> = events
        .catalog()
        .iter()
        .map(|i| i.event_type.to_string())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "directory.account.created",
            "directory.account.erased",
            "directory.account.merged",
            "directory.account.updated",
            "directory.identifier.asserted",
            "directory.identifier.retracted",
            "directory.organization.created",
            "directory.organization.erased",
            "directory.organization.merged",
            "directory.organization.unmerged",
            "directory.organization.updated",
            "directory.person.created",
            "directory.person.erased",
            "directory.person.merged",
            "directory.person.unmerged",
            "directory.person.updated",
            "directory.relation.asserted",
            "directory.relation.retracted",
        ]
    );
    for info in events.catalog() {
        assert_eq!(info.module, "directory");
        assert_eq!(info.newest_version, 1, "{}", info.event_type);
        assert!(
            !info.activity,
            "{} is not an activity entry",
            info.event_type
        );
    }
}

#[tokio::test]
async fn register_entity_registers_the_graph_row_as_the_directorys() {
    let w = wired().await;
    let (person, company) = (Uuid::now_v7(), Uuid::now_v7());
    let mut tx = w.fx.begin().await;
    let p = w
        .writer
        .register_entity(
            &mut tx,
            &register(person, EntityKind::Person, NAME, w.fx.project),
        )
        .await
        .unwrap();
    let c = w
        .writer
        .register_entity(
            &mut tx,
            &register(company, EntityKind::Organization, ORG, w.fx.project),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        (p.key.prefix().as_str(), c.key.prefix().as_str()),
        ("P", "C")
    );
    let rows: Vec<(Uuid, String, i64, String, String, Option<Uuid>)> = sqlx::query_as(
        "SELECT id, prefix, number, module, entity_type, project_id FROM graph.entity \
         WHERE id = ANY($1) ORDER BY prefix DESC",
    )
    .bind(vec![person, company])
    .fetch_all(w.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].1, "P");
    assert_eq!(rows[0].3, "directory");
    assert_eq!(rows[0].4, "person");
    assert_eq!(rows[0].2, i64::try_from(p.key.number()).unwrap());
    assert_eq!(rows[0].5, Some(w.fx.project));
    assert_eq!(
        (rows[1].1.as_str(), rows[1].3.as_str(), rows[1].4.as_str()),
        ("C", "directory", "company")
    );
}

#[tokio::test]
async fn register_entity_needs_a_graph_and_a_transaction() {
    let fx = Fx::new().await;
    // A writer built without the platform's graph cannot register.
    let mut tx = fx.begin().await;
    let err = Fx::crm()
        .register_entity(
            &mut tx,
            &register(Uuid::now_v7(), EntityKind::Person, NAME, fx.project),
        )
        .await
        .unwrap_err();
    assert_eq!(err, DirectoryError::Unavailable);
    let mut not_a_tx = ();
    let w = wired().await;
    let err = w
        .writer
        .register_entity(
            &mut not_a_tx,
            &register(Uuid::now_v7(), EntityKind::Person, NAME, w.fx.project),
        )
        .await
        .unwrap_err();
    assert_eq!(err, DirectoryError::NotATransaction);
}

/// One pass over every write that emits, with the recognisable values in the data.
async fn write_everything(w: &Wired) -> (Uuid, Uuid) {
    let fx = &w.fx;
    let (person, company) = (Uuid::now_v7(), Uuid::now_v7());
    let mut tx = fx.begin().await;
    let p = w
        .writer
        .register_entity(
            &mut tx,
            &register(person, EntityKind::Person, NAME, fx.project),
        )
        .await
        .unwrap();
    let c = w
        .writer
        .register_entity(
            &mut tx,
            &register(company, EntityKind::Organization, ORG, fx.project),
        )
        .await
        .unwrap();
    let mut pu = fx.person(i64::try_from(p.key.number()).unwrap(), NAME);
    pu.id = person;
    let mut ou = fx.organization(i64::try_from(c.key.number()).unwrap(), ORG);
    ou.id = company;
    ou.website = Some(SITE.to_owned());
    w.writer.upsert_person(&mut tx, &pu).await.unwrap();
    w.writer.upsert_organization(&mut tx, &ou).await.unwrap();
    // A second write of the same rows changes nothing and emits nothing more.
    w.writer.upsert_person(&mut tx, &pu).await.unwrap();
    let mut changed = pu.clone();
    changed.display_name = Some(format!("{NAME} Changed"));
    changed.standard.version = 2;
    w.writer.upsert_person(&mut tx, &changed).await.unwrap();
    w.writer
        .assert_identifier(&mut tx, &fx.email(person, EMAIL, AssertionMethod::Manual))
        .await
        .unwrap();
    let mut domain = fx.email(company, DOMAIN, AssertionMethod::DomainExact);
    domain.kind = IdentifierKind::Domain;
    w.writer.assert_identifier(&mut tx, &domain).await.unwrap();
    w.writer
        .assert_relation(&mut tx, &fx.works_at(person, company))
        .await
        .unwrap();
    // Another plugin supports the same identifier: one more `asserted` for its source.
    Fx::other()
        .with_events(w.events.clone())
        .assert_identifier(
            &mut tx,
            &fx.email(person, EMAIL, AssertionMethod::DomainExact),
        )
        .await
        .unwrap();
    w.writer
        .retract_relation(
            &mut tx,
            &wrapt_directory_api::RetractRelation {
                project_id: fx.project,
                kind: wrapt_directory_api::RelationKind::WorksAt,
                from_id: person,
                to_id: company,
                valid_to: None,
            },
        )
        .await
        .unwrap();
    w.writer
        .retract_identifier(
            &mut tx,
            &RetractIdentifier {
                project_id: fx.project,
                kind: IdentifierKind::Email,
                value: EMAIL.to_owned(),
            },
        )
        .await
        .unwrap();
    w.writer.mark_erased(&mut tx, person).await.unwrap();
    tx.commit().await.unwrap();
    (person, company)
}

#[tokio::test]
async fn directory_events_carry_ids_and_references_and_never_a_value() {
    let w = wired().await;
    let (person, company) = write_everything(&w).await;
    let rows = outbox(&w.fx).await;
    let types: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(
        types,
        [
            "directory.person.created",
            "directory.organization.created",
            "directory.person.updated",
            "directory.identifier.asserted",
            "directory.identifier.asserted",
            "directory.relation.asserted",
            "directory.identifier.asserted",
            "directory.relation.retracted",
            "directory.identifier.retracted",
            "directory.person.erased",
        ],
        "one event per change, none for a write that changed nothing"
    );
    for (kind, payload, module, subject) in &rows {
        assert_eq!(module, "directory", "{kind}");
        let text = format!("{payload} {subject}");
        for value in [NAME, "Zelda", EMAIL, "fixture-values", ORG, SITE, DOMAIN] {
            assert!(!text.contains(value), "{kind} carries `{value}`: {payload}");
        }
        assert!(
            payload["source_plugin"].is_string() || kind.ends_with(".erased"),
            "{kind}: {payload}"
        );
    }
    // The shape of the interesting ones.
    let by = |kind: &str, n: usize| {
        rows.iter()
            .filter(|r| r.0 == kind)
            .nth(n)
            .unwrap()
            .1
            .clone()
    };
    let created = by("directory.person.created", 0);
    assert_eq!(created["id"], json!(person));
    assert_eq!(created["source_plugin"], "crm");
    assert!(
        rows[0].3.starts_with("P-"),
        "the subject is the key: {}",
        rows[0].3
    );
    assert!(rows[1].3.starts_with("C-"));
    assert_eq!(
        by("directory.organization.created", 0)["id"],
        json!(company)
    );
    let asserted = by("directory.identifier.asserted", 0);
    assert_eq!(asserted["kind"], "email");
    assert_eq!(asserted["entity_id"], json!(person));
    assert_eq!(asserted["method"], "manual");
    assert_eq!(
        by("directory.identifier.asserted", 2)["source_plugin"],
        "fxdep"
    );
    let relation = by("directory.relation.asserted", 0);
    assert_eq!(relation["kind"], "works_at");
    assert_eq!(relation["from_id"], json!(person));
    assert_eq!(relation["to_id"], json!(company));
}

#[tokio::test]
async fn directory_events_commit_and_roll_back_with_the_write() {
    let w = wired().await;
    let fx = &w.fx;
    let person = Uuid::now_v7();
    let mut tx = fx.begin().await;
    let key = w
        .writer
        .register_entity(
            &mut tx,
            &register(person, EntityKind::Person, NAME, fx.project),
        )
        .await
        .unwrap();
    let mut pu = fx.person(i64::try_from(key.key.number()).unwrap(), NAME);
    pu.id = person;
    w.writer.upsert_person(&mut tx, &pu).await.unwrap();
    tx.rollback().await.unwrap();
    assert!(
        outbox(fx).await.is_empty(),
        "a rolled-back write leaves no event"
    );
    let graph_rows: i64 = fx
        .count("SELECT count(*) FROM graph.entity WHERE prefix = 'P'")
        .await;
    assert_eq!(graph_rows, 0, "and no graph row");
}

#[tokio::test]
async fn a_committed_write_keeps_its_event() {
    let w = wired().await;
    let fx = &w.fx;
    let person = Uuid::now_v7();
    let mut tx = fx.begin().await;
    let key = w
        .writer
        .register_entity(
            &mut tx,
            &register(person, EntityKind::Person, NAME, fx.project),
        )
        .await
        .unwrap();
    let mut pu = fx.person(i64::try_from(key.key.number()).unwrap(), NAME);
    pu.id = person;
    w.writer.upsert_person(&mut tx, &pu).await.unwrap();
    tx.commit().await.unwrap();
    let rows = outbox(fx).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].0, "directory.person.created");
}

#[tokio::test]
async fn trash_person_of_a_person_another_plugin_asserts_emits_the_retractions() {
    let w = wired().await;
    let fx = &w.fx;
    let person = fx.person(1, NAME);
    let other = Fx::other().with_events(w.events.clone());
    let mut tx = fx.begin().await;
    w.writer.upsert_person(&mut tx, &person).await.unwrap();
    w.writer
        .assert_identifier(
            &mut tx,
            &fx.email(person.id, EMAIL, AssertionMethod::Manual),
        )
        .await
        .unwrap();
    w.writer
        .assert_identifier(
            &mut tx,
            &fx.email(
                person.id,
                "second@fixture-values.example",
                AssertionMethod::Manual,
            ),
        )
        .await
        .unwrap();
    other.upsert_person(&mut tx, &person).await.unwrap();
    other
        .assert_identifier(
            &mut tx,
            &fx.email(person.id, EMAIL, AssertionMethod::DomainExact),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let before = outbox(fx).await.len();

    let mut trashed = person.clone();
    trashed.status = wrapt_directory_api::PersonStatus::Trashed;
    trashed.standard.deleted_at = Some(fx.cx.now());
    let mut tx = fx.begin().await;
    w.writer.trash_person(&mut tx, &trashed).await.unwrap();
    tx.commit().await.unwrap();

    let rows = outbox(fx).await;
    let retracted: Vec<&Value> = rows[before..]
        .iter()
        .filter(|r| r.0 == "directory.identifier.retracted")
        .map(|r| &r.1)
        .collect();
    assert_eq!(retracted.len(), 2, "{rows:?}");
    let mut closed: Vec<bool> = retracted
        .iter()
        .map(|p| p["closed"].as_bool().unwrap())
        .collect();
    closed.sort_unstable();
    assert_eq!(
        closed,
        [false, true],
        "the shared value stays, the other closes"
    );
    assert!(retracted.iter().all(|p| p["source_plugin"] == json!("crm")));
    let text = serde_json::to_string(&rows[before..]).unwrap();
    assert!(
        !text.contains("fixture-values.example"),
        "no value in an event"
    );
}
