//! The graph registration (CC4 D2, D13): keys, titles and chip states that follow changes, the
//! `deal_of` and `works_at` links, lifecycle mirroring, and the registry source.

use futures_util::TryStreamExt;
use serde_json::json;
use sqlx::Row;
use wrapt_crm_api::PERSON;
use wrapt_db::Tx;
use wrapt_graph::Access;

use crate::support::{Fx, cmd, member, pii_member};

struct Entity {
    title: String,
    chip: Option<String>,
    state: String,
}

async fn entity(fx: &Fx, prefix: &str, number: i64) -> Entity {
    let r = sqlx::query(
        "SELECT title, chip_state, state, module, entity_type FROM graph.entity WHERE prefix = $1 AND number = $2",
    )
    .bind(prefix)
    .bind(number)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    // The Directory owns the person and company prefixes since release R2 (DR5b); the deal prefix
    // stays the CRM's.
    let owner = if prefix == "D" { "crm" } else { "directory" };
    assert_eq!(r.get::<String, _>("module"), owner, "{prefix}-{number}");
    Entity {
        title: r.get("title"),
        chip: r.get("chip_state"),
        state: r.get("state"),
    }
}

/// `(kind, source, from key, to key)` of every link between CRM entities, sorted.
async fn links(fx: &Fx) -> Vec<(String, String, String, String)> {
    sqlx::query(
        "SELECT l.kind, l.source, f.prefix || '-' || f.number AS f, t.prefix || '-' || t.number AS t \
         FROM graph.link l JOIN graph.entity f ON f.id = l.from_id JOIN graph.entity t ON t.id = l.to_id \
         WHERE f.module IN ('crm', 'directory') AND t.module IN ('crm', 'directory') ORDER BY 1, 3, 4",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get("kind"), r.get("source"), r.get("f"), r.get("t")))
    .collect()
}

#[tokio::test]
async fn keys_are_sequential_and_titles_and_chip_states_follow_changes() {
    let fx = Fx::new().await;
    let cx = fx.cx(pii_member(1));
    fx.service
        .create_company(&cx, cmd(json!({"name": "Kestrel Robotics", "deal": {}})))
        .await
        .unwrap();
    fx.service
        .create_company(&cx, cmd(json!({"name": "Tessellate AI"})))
        .await
        .unwrap();
    fx.service
        .create_person(&cx, cmd(json!({"full_name": "Jonas Example"})))
        .await
        .unwrap();
    // Keys C-1, C-2, P-1, D-1 exist; titles: company name, person full name, deal = company name.
    let c = entity(&fx, "C", 1).await;
    assert_eq!(
        (c.title.as_str(), c.chip.as_deref(), c.state.as_str()),
        ("Kestrel Robotics", Some("active"), "active")
    );
    assert_eq!(entity(&fx, "C", 2).await.title, "Tessellate AI");
    let p = entity(&fx, "P", 1).await;
    assert_eq!(
        (p.title.as_str(), p.chip.as_deref()),
        ("Jonas Example", Some("active"))
    );
    let d = entity(&fx, "D", 1).await;
    assert_eq!(
        (d.title.as_str(), d.chip.as_deref()),
        ("Kestrel Robotics", Some("inbound"))
    );
    // A rename follows into the company and its deal.
    fx.service
        .update_company(
            &cx,
            "C-1",
            cmd(json!({"name": "Kestrel Robotics GmbH"})),
            None,
        )
        .await
        .unwrap();
    assert_eq!(entity(&fx, "C", 1).await.title, "Kestrel Robotics GmbH");
    assert_eq!(entity(&fx, "D", 1).await.title, "Kestrel Robotics GmbH");
    // Company status is the company's chip.
    fx.service
        .update_company(&cx, "C-1", cmd(json!({"status": "hidden"})), None)
        .await
        .unwrap();
    assert_eq!(entity(&fx, "C", 1).await.chip.as_deref(), Some("hidden"));
    // The deal's chip is its stage key through moves, closing and reopening.
    for (op, expected) in [
        ("demo", "demo"),
        ("won", "won"),
        ("lost", "lost"),
        ("pilot", "pilot"),
    ] {
        match op {
            "demo" => {
                fx.service
                    .move_deal(&cx, "D-1", cmd(json!({"stage": "demo"})), None)
                    .await
                    .unwrap();
            }
            "won" | "lost" => {
                fx.service
                    .close_deal(&cx, "D-1", cmd(json!({"outcome": op})), None)
                    .await
                    .unwrap();
            }
            _ => {
                fx.service
                    .reopen_deal(&cx, "D-1", cmd(json!({"stage": "pilot"})), None)
                    .await
                    .unwrap();
            }
        }
        assert_eq!(
            entity(&fx, "D", 1).await.chip.as_deref(),
            Some(expected),
            "{op}"
        );
    }
    // The person's title follows the name.
    fx.service
        .update_person(
            &cx,
            "P-1",
            cmd(json!({"full_name": "Jonas B. Example"})),
            None,
        )
        .await
        .unwrap();
    assert_eq!(entity(&fx, "P", 1).await.title, "Jonas B. Example");
    // A person created through a company is registered too.
    fx.service
        .add_contact(
            &cx,
            "C-2",
            cmd(json!({"person": {"full_name": "Mara Example"}})),
        )
        .await
        .unwrap();
    assert_eq!(entity(&fx, "P", 2).await.title, "Mara Example");
}

#[tokio::test]
async fn deal_of_follows_the_deal_and_works_at_follows_current_affiliations() {
    let fx = Fx::new().await;
    let cx = fx.cx(pii_member(1));
    fx.service
        .create_company(&cx, cmd(json!({"name": "Kestrel Robotics", "deal": {}})))
        .await
        .unwrap();
    fx.service
        .create_company(&cx, cmd(json!({"name": "Tessellate AI"})))
        .await
        .unwrap();
    fx.service
        .create_deal(&cx, cmd(json!({"company": "C-2"})))
        .await
        .unwrap();
    fx.service
        .create_person(&cx, cmd(json!({"full_name": "Jonas Example"})))
        .await
        .unwrap();
    assert_eq!(
        links(&fx).await,
        [
            (
                "deal_of".into(),
                "fk:company_id".into(),
                "D-1".into(),
                "C-1".into()
            ),
            (
                "deal_of".into(),
                "fk:company_id".into(),
                "D-2".into(),
                "C-2".into()
            ),
        ]
    );
    // Affiliating mirrors a system link; a former affiliation removes it; reinstating restores it.
    fx.service
        .add_contact(&cx, "C-1", cmd(json!({"person": "P-1", "title": "CTO"})))
        .await
        .unwrap();
    let works = (
        "works_at".to_owned(),
        "system".to_owned(),
        "P-1".to_owned(),
        "C-1".to_owned(),
    );
    assert!(links(&fx).await.contains(&works));
    fx.service
        .update_contact(&cx, "C-1", "P-1", cmd(json!({"is_current": false})))
        .await
        .unwrap();
    assert!(!links(&fx).await.contains(&works));
    fx.service
        .update_contact(&cx, "C-1", "P-1", cmd(json!({"is_current": true})))
        .await
        .unwrap();
    assert!(links(&fx).await.contains(&works));
    // A new person created as a contact is linked at once; two companies, two links.
    fx.service
        .add_contact(&cx, "C-2", cmd(json!({"person": "P-1"})))
        .await
        .unwrap();
    fx.service
        .add_contact(
            &cx,
            "C-2",
            cmd(json!({"person": {"full_name": "Mara Example"}})),
        )
        .await
        .unwrap();
    let works: Vec<_> = links(&fx)
        .await
        .into_iter()
        .filter(|l| l.0 == "works_at")
        .map(|l| (l.2, l.3))
        .collect();
    assert_eq!(
        works,
        [
            ("P-1".into(), "C-1".into()),
            ("P-1".into(), "C-2".into()),
            ("P-2".into(), "C-2".into())
        ]
    );
    // Removing the affiliation removes the link and nothing else.
    fx.service.remove_contact(&cx, "C-1", "P-1").await.unwrap();
    let works: Vec<_> = links(&fx)
        .await
        .into_iter()
        .filter(|l| l.0 == "works_at")
        .map(|l| (l.2, l.3))
        .collect();
    assert_eq!(
        works,
        [("P-1".into(), "C-2".into()), ("P-2".into(), "C-2".into())]
    );
    assert_eq!(
        links(&fx).await.iter().filter(|l| l.0 == "deal_of").count(),
        2
    );
    // `linked has` finds the people of a company through the mirrored link.
    let people: i64 = fx
        .scalar("SELECT count(*) FROM graph.link l JOIN graph.entity t ON t.id = l.to_id WHERE l.kind = 'works_at' AND t.number = 2 AND t.prefix = 'C'")
        .await;
    assert_eq!(people, 2);
}

#[tokio::test]
async fn delete_and_restore_mirror_the_company_and_its_deals() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    fx.service
        .create_company(&cx, cmd(json!({"name": "Kestrel Robotics", "deal": {}})))
        .await
        .unwrap();
    fx.service
        .create_company(&cx, cmd(json!({"name": "Tessellate AI", "deal": {}})))
        .await
        .unwrap();
    fx.service.delete_company(&cx, "C-1", None).await.unwrap();
    assert_eq!(entity(&fx, "C", 1).await.state, "deleted");
    assert_eq!(entity(&fx, "D", 1).await.state, "deleted");
    assert_eq!(entity(&fx, "C", 2).await.state, "active");
    assert_eq!(entity(&fx, "D", 2).await.state, "active");
    fx.service.restore_company(&cx, "C-1").await.unwrap();
    assert_eq!(entity(&fx, "C", 1).await.state, "active");
    assert_eq!(entity(&fx, "D", 1).await.state, "active");
}

#[tokio::test]
async fn the_registry_source_matches_the_tables_through_every_kind_of_change() {
    let fx = Fx::new().await;
    let cx = fx.cx(pii_member(1));
    let source = wrapt_crm::registry_source(fx.test.db().clone());
    assert_eq!(source.module(), "crm");
    fx.service
        .create_company(&cx, cmd(json!({"name": "Kestrel Robotics", "deal": {}})))
        .await
        .unwrap();
    fx.service
        .create_company(
            &cx,
            cmd(json!({"name": "Tessellate AI", "deal": {"stage": "demo"}})),
        )
        .await
        .unwrap();
    fx.service
        .add_contact(
            &cx,
            "C-1",
            cmd(json!({"person": {"full_name": "Jonas Example"}})),
        )
        .await
        .unwrap();
    let rows: Vec<_> = source.registry_rows(None).try_collect().await.unwrap();
    // 2 companies, 1 person, 2 deals; each with its title and chip.
    assert_eq!(rows.len(), 5);
    let mut titles: Vec<_> = rows
        .iter()
        .map(|r| (r.title.clone(), r.chip_state.clone().unwrap()))
        .collect();
    titles.sort();
    assert_eq!(
        titles,
        [
            ("Jonas Example".into(), "active".into()),
            ("Kestrel Robotics".into(), "active".into()),
            ("Kestrel Robotics".into(), "inbound".into()),
            ("Tessellate AI".into(), "active".into()),
            ("Tessellate AI".into(), "demo".into()),
        ]
    );
    let check = |label: &'static str| {
        let (fx, source) = (&fx, source.clone());
        async move {
            let cx = fx.system_cx();
            let report = fx
                .graph
                .check_consistency(fx.test.db(), &cx, &[source])
                .await
                .unwrap();
            assert!(
                report.module("crm").unwrap().is_consistent(),
                "{label}: {report:?}"
            );
        }
    };
    check("created").await;
    fx.service
        .update_company(
            &cx,
            "C-1",
            cmd(json!({"name": "Kestrel GmbH", "status": "hidden"})),
            None,
        )
        .await
        .unwrap();
    fx.service
        .update_person(
            &cx,
            "P-1",
            cmd(json!({"full_name": "Jonas B. Example"})),
            None,
        )
        .await
        .unwrap();
    fx.service
        .move_deal(&cx, "D-2", cmd(json!({"stage": "pilot"})), None)
        .await
        .unwrap();
    fx.service
        .close_deal(&cx, "D-1", cmd(json!({"outcome": "lost"})), None)
        .await
        .unwrap();
    check("changed").await;
    fx.service.delete_company(&cx, "C-2", None).await.unwrap();
    check("deleted").await;
    fx.service.restore_company(&cx, "C-2").await.unwrap();
    check("restored").await;
}

#[tokio::test]
async fn a_bare_key_in_prose_is_not_a_link_but_an_explicit_ref_is() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    for name in ["Kestrel Robotics", "Tessellate AI", "Driftwood CMS"] {
        fx.service
            .create_company(&cx, cmd(json!({"name": name, "deal": {}})))
            .await
            .unwrap();
    }
    let registry = fx.graph.registry();
    for prefix in [wrapt_crm_api::COMPANY, PERSON, wrapt_crm_api::DEAL] {
        assert!(!registry.autodetect(prefix), "{prefix}");
    }
    // The source of a mention is any entity of the writing module; use company C-1's own text.
    let id: uuid::Uuid = fx
        .scalar("SELECT id FROM crm.company WHERE number = 1")
        .await;
    let mut tx = Tx::begin(fx.test.db(), wrapt_crm::SCHEMA, &cx)
        .await
        .unwrap();
    let diff = fx
        .graph
        .sync_mentions_in_markdown(
            &mut tx,
            Access::System,
            id,
            "notes",
            "Met C-3 and D-2 today, see [[D-1]].",
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(diff.added, 1);
    let mentioned: Vec<String> = sqlx::query_scalar(
        "SELECT t.prefix || '-' || t.number FROM graph.link l JOIN graph.entity t ON t.id = l.to_id WHERE l.kind = 'mentions'",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(mentioned, ["D-1"]);
}

/// The nightly consistency job reports nothing on a release R2 database (DR5b): the Directory's
/// source and the CRM's, which both still list `P`/`C`, agree with `graph.entity` for people and
/// companies in every state, and for a row whose module is `crm` (what release R1 creates after a
/// rollback).
#[tokio::test]
async fn consistency_reports_nothing_for_people_and_companies_in_every_state() {
    use wrapt_crm_api::EraseMode;
    let fx = Fx::new().await;
    let cx = fx.cx(pii_member(1));
    let admin = fx.cx(crate::support::pii_admin(1));
    let svc = &fx.service;
    for name in [
        "Active Co",
        "Hidden Co",
        "Trashed Co",
        "Hidden Trashed Co",
        "Merged Co",
    ] {
        svc.create_company(&cx, cmd(json!({"name": name})))
            .await
            .unwrap();
    }
    svc.update_company(&cx, "C-2", cmd(json!({"status": "hidden"})), None)
        .await
        .unwrap();
    svc.update_company(&cx, "C-4", cmd(json!({"status": "hidden"})), None)
        .await
        .unwrap();
    svc.delete_company(&cx, "C-3", None).await.unwrap();
    svc.delete_company(&cx, "C-4", None).await.unwrap();
    svc.merge_company(&admin, "C-5", cmd(json!({"into": "C-1"})), None)
        .await
        .unwrap();
    for name in [
        "Active Person",
        "Erased Person",
        "Merged Person",
        "Rolled Back Person",
    ] {
        svc.create_person(&cx, cmd(json!({"full_name": name, "emails": [{"email": format!("{}@fixture.example", name.replace(' ', "."))}]})))
            .await
            .unwrap();
    }
    svc.merge_person(&admin, "P-3", cmd(json!({"into": "P-1"})), None)
        .await
        .unwrap();
    wrapt_crm::privacy(fx.deps.clone())
        .erase(
            &fx.system_cx(),
            &wrapt_crm_api::SubjectIdentifiers {
                emails: Vec::new(),
                person_refs: vec!["P-2".into()],
            },
            EraseMode::Delete,
        )
        .await
        .unwrap();
    // A person release R1 created after a rollback: module `crm`.
    sqlx::query("UPDATE graph.entity SET module = 'crm' WHERE prefix = 'P' AND number = 4")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let sources = [
        wrapt_crm::registry_source(fx.test.db().clone()),
        wrapt_directory::registry_source(fx.test.db().clone()),
    ];
    let report = fx
        .graph
        .check_consistency(fx.test.db(), &fx.system_cx(), &sources)
        .await
        .unwrap();
    assert!(report.is_consistent(), "{report:#?}");
    assert!(report.module("directory").unwrap().checked > 0);
}
