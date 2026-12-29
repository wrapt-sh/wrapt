//! The openers of a contact (ADR-0126 section 9), the copy the graph and the search read: who
//! writes them, what a change announces, and what a row without them means. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::{Value, json};
use sqlx::{query, query_scalar};
use support::write::new_widget;
use support::{GraphDb, gadgets_tx, outbox_db, widgets_tx};
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::{
    DataClass, ModuleOff, Opener, Principal, PrincipalKind, ProjectSet, Role,
};
use wrapt_events::{AclSnapshot, ContactTerm};
use wrapt_graph::{Access, GraphError, LinkSource, NewLink};

const A: Uuid = Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0a01);
const B: Uuid = Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0b02);

fn openers(list: &[&str]) -> Vec<Opener> {
    list.iter().map(|o| Opener::from(*o)).collect()
}

async fn db() -> GraphDb {
    let (g, _events) = outbox_db().await;
    for (id, slug) in [(A, "alpha"), (B, "bravo")] {
        query("INSERT INTO projects.project (id, slug, name) VALUES ($1, $2, $2)")
            .bind(id)
            .bind(slug)
            .execute(g.test.admin())
            .await
            .unwrap();
    }
    g
}

/// A widget in `project`, told `list`, that is then made a contact.
async fn contact(g: &GraphDb, project: Uuid, list: Option<&[&str]>) -> Uuid {
    let e = new_widget("Mira Okafor");
    let id = e.id;
    let mut tx = widgets_tx(g, "alice").await;
    g.graph
        .register_entity_in_project(&mut tx, e, Some(project))
        .await
        .unwrap();
    if let Some(list) = list {
        assert!(
            g.graph
                .set_openers(&mut tx, id, &openers(list))
                .await
                .unwrap()
        );
    }
    tx.commit().await.unwrap();
    query("UPDATE graph.entity SET module = 'directory' WHERE id = $1")
        .bind(id)
        .execute(g.test.admin())
        .await
        .unwrap();
    id
}

async fn stored(g: &GraphDb, id: Uuid) -> Option<Vec<String>> {
    query_scalar("SELECT openers FROM graph.entity WHERE id = $1")
        .bind(id)
        .fetch_one(g.test.admin())
        .await
        .unwrap()
}

async fn notices(g: &GraphDb) -> Vec<Value> {
    query_scalar(
        "SELECT acl FROM events.outbox WHERE type = 'graph.entity.acl_changed' ORDER BY id",
    )
    .fetch_all(g.test.admin())
    .await
    .unwrap()
}

async fn widget(g: &GraphDb) -> Uuid {
    let e = new_widget("Mira Okafor");
    let id = e.id;
    let mut tx = widgets_tx(g, "alice").await;
    g.graph
        .register_entity_in_project(&mut tx, e, Some(A))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    id
}

#[tokio::test]
async fn only_the_owner_sets_them() {
    let g = db().await;
    let id = widget(&g).await;
    let mut tx = gadgets_tx(&g, "alice").await;
    let refused = g
        .graph
        .set_openers(&mut tx, id, &openers(&["crm/crm/"]))
        .await;
    assert!(
        matches!(refused, Err(GraphError::NotOwner { .. })),
        "{refused:?}"
    );
    let unknown = g.graph.set_openers(&mut tx, Uuid::now_v7(), &[]).await;
    assert!(matches!(unknown, Err(GraphError::NotFound)), "{unknown:?}");
    tx.rollback().await.unwrap();
    assert_eq!(stored(&g, id).await, None);
    // a merged contact keeps the list it had
    let winner = widget(&g).await;
    let mut tx = widgets_tx(&g, "alice").await;
    g.graph
        .set_openers(&mut tx, id, &openers(&["crm/crm/"]))
        .await
        .unwrap();
    g.graph.merge(&mut tx, id, winner).await.unwrap();
    assert!(!g.graph.set_openers(&mut tx, id, &[]).await.unwrap());
    tx.commit().await.unwrap();
    assert_eq!(stored(&g, id).await.unwrap(), ["crm/crm/"]);
}

#[tokio::test]
async fn a_change_emits_acl_changed() {
    let g = db().await;
    let id = widget(&g).await;
    let set = |list: &'static [&'static str]| {
        let g = &g;
        async move {
            let mut tx = widgets_tx(g, "alice").await;
            let changed = g
                .graph
                .set_openers(&mut tx, id, &openers(list))
                .await
                .unwrap();
            tx.commit().await.unwrap();
            changed
        }
    };
    // told for the first time, and only what the CRM's rule said already: no event
    assert!(set(&["crm/crm/"]).await);
    assert_eq!(notices(&g).await.len(), 0);
    // one more plugin knows it: stored sorted and once, announced with the term that opens it
    let web = "web-analytics/web/analytics.pii";
    assert!(set(&["web-analytics/web/analytics.pii", "crm/crm/", "crm/crm/"]).await);
    assert_eq!(stored(&g, id).await.unwrap(), ["crm/crm/", web]);
    let told = notices(&g).await;
    assert_eq!(told.len(), 1);
    assert_eq!(
        told[0]["contacts"],
        json!([{"id": id, "project": A, "openers": ["crm/crm/", web]}])
    );
    // the same list again changes and announces nothing
    assert!(!set(&["crm/crm/", "web-analytics/web/analytics.pii"]).await);
    assert_eq!(notices(&g).await.len(), 1);
    // the first list of a contact that the CRM does not know is announced
    let other = widget(&g).await;
    let mut tx = widgets_tx(&g, "alice").await;
    g.graph
        .set_openers(&mut tx, other, &openers(&[web]))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(notices(&g).await.len(), 2);
}

#[tokio::test]
async fn a_row_the_previous_release_wrote_reads_as_the_crms() {
    let g = db().await;
    let id = contact(&g, A, None).await;
    assert_eq!(stored(&g, id).await, None);
    let session = Principal::new(UserId::new(), Role::Member, PrincipalKind::Session)
        .with_projects(ProjectSet::All)
        .with_sources_off(Vec::<String>::new());
    let token = |scope: &str| {
        session
            .clone()
            .with_scopes([scope.parse().unwrap()].into_iter().collect())
    };
    let reads = |p: Principal| {
        let g = &g;
        async move {
            let mut tx = widgets_tx(g, "alice").await;
            let acl = g.graph.entity_acl(&mut tx, &p, &[id]).await.unwrap();
            tx.rollback().await.unwrap();
            acl.get(&id).map(|e| e.openers.clone())
        }
    };
    assert_eq!(reads(session.clone()).await, Some(None));
    assert_eq!(reads(token("crm:read")).await, Some(None));
    assert_eq!(reads(token("web:read")).await, None);
    let off = session.clone().with_modules_off([ModuleOff {
        module: "crm".to_owned(),
        project: A,
    }]);
    assert_eq!(reads(off).await, None);
    assert_eq!(
        reads(session.clone().with_sources_off(["crm".to_owned()])).await,
        None
    );
}

#[tokio::test]
async fn an_event_about_two_contacts_keeps_both_terms() {
    let g = db().await;
    let by_crm = contact(&g, A, Some(&["crm/crm/"])).await;
    let by_web = contact(&g, B, Some(&["web-analytics/web/analytics.pii"])).await;
    let mut tx = widgets_tx(&g, "alice").await;
    let acls = g
        .graph
        .entity_acl_any(&mut tx, &[by_crm, by_web])
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    let both = AclSnapshot::conjunction(&acls[&by_crm].snapshot(), &acls[&by_web].snapshot());
    assert_eq!(
        both,
        AclSnapshot::conjunction(&acls[&by_web].snapshot(), &acls[&by_crm].snapshot())
    );
    let mut expected = vec![
        ContactTerm {
            id: by_crm,
            project: Some(A),
            openers: openers(&["crm/crm/"]),
        },
        ContactTerm {
            id: by_web,
            project: Some(B),
            openers: openers(&["web-analytics/web/analytics.pii"]),
        },
    ];
    expected.sort_by_key(|c| c.id);
    assert_eq!(both.contacts, expected);
    // the snapshot of an earlier release has none and still reads
    let mut old = serde_json::to_value(&both).unwrap();
    old.as_object_mut().unwrap().remove("contacts");
    let old: AclSnapshot = serde_json::from_value(old).unwrap();
    assert!(old.contacts.is_empty());
    assert!(
        serde_json::to_value(AclSnapshot::org())
            .unwrap()
            .get("contacts")
            .is_none()
    );
}

/// A contact's row can have a class that none of its openers asks: a snapshot says it, and that it
/// is the contact's own. What a linked entity needs itself stays, also when it is the same class.
#[tokio::test]
async fn a_snapshot_says_which_classes_are_the_contacts_own() {
    let g = db().await;
    let classed = async |id: Uuid| {
        query(
            "UPDATE graph.entity SET data_class = 'analytics.pii', data_classes = '{analytics.pii}' \
             WHERE id = $1",
        )
        .bind(id)
        .execute(g.test.admin())
        .await
        .unwrap();
    };
    let person = widget(&g).await;
    let (plain, private) = (widget(&g).await, widget(&g).await);
    classed(person).await;
    classed(private).await;
    let mut tx = widgets_tx(&g, "alice").await;
    g.graph
        .set_openers(&mut tx, person, &openers(&["meetings/meetings/crm.pii"]))
        .await
        .unwrap();
    for to in [plain, private] {
        let link = NewLink {
            from: person,
            to,
            kind: "relates_to".to_owned(),
            source: LinkSource::System,
            anchor: None,
        };
        g.graph.link(&mut tx, Access::System, link).await.unwrap();
    }
    let acls = g
        .graph
        .entity_acl_any(&mut tx, &[person, private])
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(acls[&person].snapshot().besides_contacts, Some(Vec::new()));
    assert_eq!(acls[&private].snapshot().besides_contacts, None);
    let told = notices(&g).await;
    let links: Vec<Value> =
        query_scalar("SELECT acl FROM events.outbox WHERE type = 'graph.link.created' ORDER BY id")
            .fetch_all(g.test.admin())
            .await
            .unwrap();
    assert_eq!((told.len(), links.len()), (1, 2));
    for acl in told.iter().chain(&links) {
        assert_eq!(acl["data_class"], "analytics.pii", "for an older process");
    }
    assert_eq!(told[0]["besides_contacts"], json!([]));
    assert_eq!(links[0]["besides_contacts"], json!([]));
    assert_eq!(links[1].get("besides_contacts"), None, "every class");
}

/// A reader of contacts: every project, the given classes, the given plugins off.
fn reader(classes: &[DataClass], off: &[&str]) -> Principal {
    Principal::new(UserId::new(), Role::Member, PrincipalKind::Session)
        .with_data_classes(classes.iter().copied().collect())
        .with_projects(ProjectSet::All)
        .with_sources_off(off.iter().map(|s| (*s).to_owned()))
}

#[tokio::test]
async fn a_contact_opens_in_the_crm_only_where_the_crm_admits_the_reader() {
    use wrapt_graph::ResolveState::{Active, Restricted, Unavailable};
    let g = db().await;
    let web = "web-analytics/web/analytics.pii";
    let a = contact(&g, A, Some(&["crm/crm/"])).await;
    let b = contact(&g, A, Some(&["web-analytics/web/analytics.pii"])).await;
    let ab = contact(&g, A, Some(&["crm/crm/", web])).await;
    let untold = contact(&g, A, None).await;
    let key = |id: Uuid| {
        let g = &g;
        async move {
            query_scalar::<_, String>(
                "SELECT prefix || '-' || number FROM graph.entity WHERE id = $1",
            )
            .bind(id)
            .fetch_one(g.test.admin())
            .await
            .unwrap()
        }
    };
    let keys = [key(a).await, key(b).await, key(ab).await, key(untold).await];
    let page = |i: usize| Some(format!("/widgets/{}", keys[i]));
    let panel = |i: usize| Some(format!("/?peek={}", keys[i]));
    let crm_off_in_a = |p: Principal| {
        p.with_modules_off([ModuleOff {
            module: "crm".to_owned(),
            project: A,
        }])
    };
    let token = |scopes: &[&str]| {
        reader(&[DataClass::AnalyticsPii], &[])
            .with_scopes(scopes.iter().map(|s| s.parse().unwrap()).collect())
    };
    let pii = &[DataClass::AnalyticsPii][..];
    let gone = (Unavailable, None);
    let hidden = (Restricted, None);
    let cases = [
        (
            "everything on",
            reader(pii, &[]),
            [
                (Active, page(0)),
                (Active, panel(1)),
                (Active, page(2)),
                (Active, page(3)),
            ],
        ),
        (
            "the CRM disabled",
            reader(pii, &["crm"]),
            [
                gone.clone(),
                (Active, panel(1)),
                (Active, panel(2)),
                gone.clone(),
            ],
        ),
        (
            "the CRM off in the project",
            crm_off_in_a(reader(pii, &[])),
            [
                gone.clone(),
                (Active, panel(1)),
                (Active, panel(2)),
                gone.clone(),
            ],
        ),
        (
            "without the class",
            reader(&[], &["crm"]),
            [gone.clone(), hidden.clone(), hidden, gone.clone()],
        ),
        (
            "a token for the CRM",
            token(&["crm:read", "dc:analytics.pii"]),
            [
                (Active, page(0)),
                gone.clone(),
                (Active, page(2)),
                (Active, page(3)),
            ],
        ),
        (
            "a token for Web",
            token(&["web:read", "dc:analytics.pii"]),
            [gone.clone(), (Active, panel(1)), (Active, panel(2)), gone],
        ),
    ];
    for (name, p, expected) in cases {
        let refs: Vec<_> = keys.iter().map(|k| k.parse().unwrap()).collect();
        let mut tx = widgets_tx(&g, "alice").await;
        let got: Vec<_> = g
            .graph
            .resolve(&mut tx, &p, &refs)
            .await
            .unwrap()
            .into_iter()
            .map(|r| (r.state, r.url))
            .collect();
        tx.rollback().await.unwrap();
        assert_eq!(got, expected, "{name}");
    }
}
