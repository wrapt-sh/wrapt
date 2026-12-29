//! Who may open a contact follows what the plugins state about it (ADR-0126 section 9): the
//! Directory writes the openers to the graph in the transaction that changes a source or a
//! statement, and a comparison repairs what an older release left. Needs
//! `WRAPT_TEST_DATABASE_URL`. Fictional data only.

use serde_json::json;
use uuid::Uuid;
use wrapt_core::time::Clock;
use wrapt_crm_api::{CreatePerson, MergePerson};
use wrapt_db::{Schema, Tx};
use wrapt_directory::OpenersCheck;
use wrapt_directory_api::{
    AssertIdentifier, AssertRelation, AssertionMethod, CreationPolicy, DirectoryWrites,
    EnsurePerson, IdentifierKind, OrganizationLink, RelationKind, RetractIdentifier,
    RetractRelation, SourceArrival,
};
use wrapt_plugins_api::{PluginState, PluginsService as _};
use wrapt_projects_api::DEFAULT_PROJECT_ID;

use crate::merge::{W, force_state, world};
use crate::support::sources::{Admin, serve};

const VISITORS: &str = "web-analytics.identified_visitors";

/// The graph's copy: `None` while it was never told.
pub(crate) async fn copy(w: &W, id: Uuid) -> Option<Vec<String>> {
    sqlx::query_scalar("SELECT openers FROM graph.entity WHERE id = $1")
        .bind(id)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap()
}

/// Asserts the copies, and that a comparison with the Directory's tables finds nothing to repair.
pub(crate) async fn open_through(w: &W, wanted: &[(Uuid, &[&str])]) {
    for (id, openers) in wanted {
        assert_eq!(copy(w, *id).await.unwrap_or_default(), *openers, "{id}");
    }
    assert_eq!(compare(w).await, 0, "the copies equal the Directory");
}

async fn compare(w: &W) -> u64 {
    let p = &w.t.app.platform;
    OpenersCheck::new(p.db.clone(), p.graph.clone())
        .run(&w.cx)
        .await
        .unwrap()
}

/// How many changes of who may see `id` were announced.
async fn announced(w: &W, id: Uuid) -> i64 {
    w.count(&format!(
        "SELECT count(*) FROM events.outbox WHERE type = 'graph.entity.acl_changed' \
         AND subject_id = '{id}'"
    ))
    .await
}

/// Runs `call` with the writer of `plugin` in one transaction of its own.
pub(crate) async fn as_plugin(
    w: &W,
    plugin: &str,
    call: impl AsyncFnOnce(&dyn DirectoryWrites, &mut Tx),
) {
    let mut tx = begin(w, plugin).await;
    let writer = wrapt_app::modules::directory::writer_for(&w.t.app.platform, plugin);
    call(&*writer, &mut tx).await;
    tx.commit().await.unwrap();
}

/// A transaction of `plugin`.
pub(crate) async fn begin(w: &W, plugin: &str) -> Tx {
    let schema = match plugin {
        "web-analytics" => "web",
        own => own,
    };
    Tx::begin(w.t.test.db(), Schema::parse(schema).unwrap(), &w.cx)
        .await
        .unwrap()
}

pub(crate) fn email(person: Uuid, value: &str, class: Option<&str>) -> AssertIdentifier {
    AssertIdentifier {
        project_id: DEFAULT_PROJECT_ID,
        entity_id: person,
        kind: IdentifierKind::Email,
        value: value.to_owned(),
        match_key: Some(value.to_owned()),
        is_primary: false,
        method: AssertionMethod::EmailExact,
        confidence: None,
        evidence: json!({}),
        data_class: class.map(str::to_owned),
    }
}

pub(crate) fn works_at(person: Uuid, organization: Uuid, class: Option<&str>) -> AssertRelation {
    AssertRelation {
        project_id: DEFAULT_PROJECT_ID,
        kind: RelationKind::WorksAt,
        from_id: person,
        to_id: organization,
        method: AssertionMethod::Form,
        confidence: None,
        evidence: json!({}),
        data_class: class.map(str::to_owned),
        valid_from: None,
    }
}

/// The person of an identified visitor, made by the creation source of Web Analytics.
async fn visitor(w: &W, address: &str) -> Uuid {
    serve(&w.t).await;
    Admin::new(&w.t).await.switch(VISITORS, true).await;
    let mut made = None;
    as_plugin(w, "web-analytics", async |writer, tx| {
        let request = EnsurePerson {
            project: DEFAULT_PROJECT_ID,
            email: address.to_owned(),
            display_name: Some("Vic Visitor".to_owned()),
            policy: CreationPolicy::IfSourceEnabled {
                source: VISITORS.to_owned(),
                arrival: SourceArrival::At(w.t.clock.now()),
                evidence: json!({"site": "acme"}),
            },
            method: AssertionMethod::EmailExact,
            organization: OrganizationLink::ByDomain,
        };
        let done = writer.ensure_person(tx, &request).await.unwrap();
        made = done.person.map(|p| p.id);
    })
    .await;
    made.unwrap()
}

#[tokio::test]
async fn each_way_a_contact_is_made_names_its_sources() {
    let w = world().await;
    let (_, crm) = w.person("Ada Example", "ada@known.example").await;
    let (_, company) = w.company("Known Works", "known.example").await;
    let form = w.web_person("web-analytics", "wes@form.example").await;
    let made = visitor(&w, "vic@visitor.example").await;
    open_through(
        &w,
        &[
            (crm, &["crm/crm/"]),
            (company, &["crm/crm/"]),
            (form, &["web-analytics/web/crm.pii"]),
            (made, &["web-analytics/web/analytics.pii"]),
        ],
    )
    .await;
    assert_eq!(announced(&w, crm).await, 0, "the CRM's rule as it was");
    assert_eq!(announced(&w, made).await, 1);

    // The CRM creates the same person: it takes the record over, class included.
    let body: CreatePerson = serde_json::from_value(json!({
        "full_name": "Vic Visitor", "emails": [{"email": "vic@visitor.example"}]
    }))
    .unwrap();
    w.crm.create_person(&w.admin, body).await.unwrap();
    open_through(
        &w,
        &[(made, &["crm/crm/", "web-analytics/web/analytics.pii"])],
    )
    .await;
}

/// A statement added, its class changed, and withdrawn; on a person and on both ends of a
/// relation. The change is announced once each time, with the new openers in the same
/// transaction, and saying the same again changes nothing.
#[tokio::test]
async fn a_statement_changes_the_openers_with_itself() {
    let w = world().await;
    let (_, ada) = w.person("Ada Example", "ada@known.example").await;
    let (_, works) = w.company("Known Works", "known.example").await;
    for class in [Some("analytics.pii"), Some("analytics.pii"), None] {
        as_plugin(&w, "web-analytics", async |writer, tx| {
            let said = email(ada, "ada@known.example", class);
            writer.assert_identifier(tx, &said).await.unwrap();
        })
        .await;
        let web = format!("web-analytics/web/{}", class.unwrap_or("crm.pii"));
        open_through(&w, &[(ada, &["crm/crm/", web.as_str()])]).await;
    }
    assert_eq!(announced(&w, ada).await, 2);
    as_plugin(&w, "web-analytics", async |writer, tx| {
        let relation = works_at(ada, works, Some("analytics.pii"));
        writer.assert_relation(tx, &relation).await.unwrap();
    })
    .await;
    open_through(
        &w,
        &[
            (
                ada,
                &[
                    "crm/crm/",
                    "web-analytics/web/analytics.pii",
                    "web-analytics/web/crm.pii",
                ],
            ),
            (works, &["crm/crm/", "web-analytics/web/analytics.pii"]),
        ],
    )
    .await;
    // The events of the same call carry the openers of both ends.
    let contacts: Vec<serde_json::Value> = sqlx::query_scalar(
        "SELECT acl -> 'contacts' FROM events.outbox WHERE type = 'directory.relation.asserted' \
         AND payload ->> 'source_plugin' = 'web-analytics'",
    )
    .fetch_all(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(contacts.len(), 1);
    let ids: Vec<&str> = contacts[0]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [ada.to_string(), works.to_string()]);
    as_plugin(&w, "web-analytics", async |writer, tx| {
        let (value, project_id) = ("ada@known.example".to_owned(), DEFAULT_PROJECT_ID);
        let end = RetractIdentifier {
            project_id,
            kind: IdentifierKind::Email,
            value,
        };
        writer.retract_identifier(tx, &end).await.unwrap();
        let end = RetractRelation {
            project_id,
            kind: RelationKind::WorksAt,
            from_id: ada,
            to_id: works,
            valid_to: None,
        };
        writer.retract_relation(tx, &end).await.unwrap();
    })
    .await;
    // The plugin stays a source with nothing of its own left: it counts as personal data.
    for id in [ada, works] {
        open_through(&w, &[(id, &["crm/crm/", "web-analytics/web/crm.pii"])]).await;
    }
}

/// The person of a creation source has the class of the source. Its events say that this class is
/// the contact's own, so that whoever opens the contact without it sees them.
#[tokio::test]
async fn an_event_says_which_class_is_the_contacts_own() {
    let w = world().await;
    let (_, works) = w.company("Known Works", "known.example").await;
    let made = visitor(&w, "vic@visitor.example").await;
    as_plugin(&w, "web-analytics", async |writer, tx| {
        let relation = works_at(made, works, None);
        writer.assert_relation(tx, &relation).await.unwrap();
    })
    .await;
    let acls: Vec<(String, serde_json::Value)> = sqlx::query_as(
        "SELECT type, acl FROM events.outbox WHERE subject_id = $1 AND type LIKE 'directory.%'",
    )
    .bind(made)
    .fetch_all(w.t.test.admin())
    .await
    .unwrap();
    for wanted in ["directory.person.created", "directory.relation.asserted"] {
        assert!(acls.iter().any(|(kind, _)| kind == wanted), "{wanted}");
    }
    for (kind, acl) in acls {
        assert_eq!(acl["data_class"], "analytics.pii", "{kind}");
        assert_eq!(acl["besides_contacts"], json!([]), "{kind}");
    }
}

/// What a plugin adds to a contact (its own kind of identifier) makes it a source; the end of
/// what a creation source wrote leaves the contact with nobody.
#[tokio::test]
async fn an_addition_and_an_expiry_move_the_openers() {
    let w = world().await;
    let (_, ada) = w.person("Ada Example", "ada@known.example").await;
    let place = |on: Option<Uuid>| wrapt_directory_api::PlaceIdentifier {
        kind: "analytics.user".to_owned(),
        value: "toucan:u_1".to_owned(),
        from: Some(ada),
        to: on,
        method: AssertionMethod::EmailExact,
        confidence: None,
    };
    for (on, wanted) in [
        (
            Some(ada),
            &[
                "analytics/product/crm.pii",
                "analytics/web/crm.pii",
                "crm/crm/",
            ][..],
        ),
        (None, &["crm/crm/"][..]),
    ] {
        as_plugin(&w, "analytics", async |writer, tx| {
            writer.place_identifiers(tx, &[place(on)]).await.unwrap();
        })
        .await;
        open_through(&w, &[(ada, wanted)]).await;
    }

    let vic = visitor(&w, "vic@visitor.example").await;
    as_plugin(&w, "web-analytics", async |writer, tx| {
        let all = writer.source_statements_after(tx, None, 100).await.unwrap();
        let ids: Vec<Uuid> = all.iter().map(|s| s.id).collect();
        assert_eq!(writer.end_source_statements(tx, &ids).await.unwrap(), 1);
    })
    .await;
    open_through(&w, &[(vic, &["//analytics.pii"])]).await;
}

#[tokio::test]
async fn trash_restore_merge_and_undo_move_the_openers() {
    let w = world().await;
    let (ada_key, ada) = w.person("Ada Example", "ada@known.example").await;
    let (bea_key, bea) = w.person("Bea Example", "bea@known.example").await;
    let (works_key, works) = w.company("Known Works", "known.example").await;
    let both: &[&str] = &["crm/crm/", "web-analytics/web/analytics.pii"];
    let crm: &[&str] = &["crm/crm/"];
    let web: &[&str] = &["web-analytics/web/analytics.pii"];
    as_plugin(&w, "web-analytics", async |writer, tx| {
        let said = email(ada, "ada@known.example", Some("analytics.pii"));
        writer.assert_identifier(tx, &said).await.unwrap();
        let relation = works_at(ada, works, Some("analytics.pii"));
        writer.assert_relation(tx, &relation).await.unwrap();
    })
    .await;
    open_through(&w, &[(ada, both), (bea, crm), (works, both)]).await;

    // The CRM deletes the company Web knows: its part goes, and comes back with the restore.
    w.crm
        .delete_company(&w.admin, &works_key, None)
        .await
        .unwrap();
    open_through(&w, &[(works, web)]).await;
    w.crm.restore_company(&w.admin, &works_key).await.unwrap();
    open_through(&w, &[(works, both)]).await;

    // Merged into the person only the CRM knows, which Web knows too from then on.
    let into: MergePerson = serde_json::from_value(json!({"into": bea_key})).unwrap();
    w.crm
        .merge_person(&w.admin, &ada_key, into, None)
        .await
        .unwrap();
    open_through(&w, &[(bea, both), (works, both), (ada, both)]).await;
    let terms: serde_json::Value = sqlx::query_scalar(
        "SELECT acl -> 'contacts' FROM events.outbox WHERE type = 'directory.person.merged'",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(terms.as_array().map(Vec::len), Some(2), "{terms}");
    let record: Uuid = sqlx::query_scalar("SELECT id FROM directory.merge_record")
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    w.merges().unmerge(&w.admin, record).await.unwrap();
    open_through(&w, &[(ada, both), (bea, crm), (works, both)]).await;
}

#[tokio::test]
async fn a_purge_takes_the_plugin_from_the_openers() {
    let w = world().await;
    let (_, ada) = w.person("Ada Example", "ada@known.example").await;
    let (_, works) = w.company("Known Works", "known.example").await;
    let wes = w.web_person("web-analytics", "wes@form.example").await;
    as_plugin(&w, "web-analytics", async |writer, tx| {
        let relation = works_at(ada, works, None);
        writer.assert_relation(tx, &relation).await.unwrap();
        let relation = works_at(wes, works, Some("analytics.pii"));
        writer.assert_relation(tx, &relation).await.unwrap();
    })
    .await;
    open_through(
        &w,
        &[
            (ada, &["crm/crm/", "web-analytics/web/crm.pii"]),
            (
                works,
                &[
                    "crm/crm/",
                    "web-analytics/web/analytics.pii",
                    "web-analytics/web/crm.pii",
                ],
            ),
        ],
    )
    .await;
    force_state(&w.t, "web-analytics", PluginState::Maintenance).await;
    let p = &w.t.app.platform;
    p.plugins
        .purge(&w.admin, "web-analytics", "web-analytics")
        .await
        .unwrap();
    open_through(&w, &[(ada, &["crm/crm/"]), (works, &["crm/crm/"])]).await;
}

/// An upgrade finds copies that were never written, and a return from an older release finds old
/// ones. The comparison fills and repairs them and leaves the rest alone.
#[tokio::test]
async fn the_comparison_fills_and_repairs() {
    let w = world().await;
    let (_, ada) = w.person("Ada Example", "ada@known.example").await;
    let (_, bea) = w.person("Bea Example", "bea@known.example").await;
    let wes = w.web_person("web-analytics", "wes@form.example").await;
    let seen = (announced(&w, ada).await, announced(&w, wes).await);
    sqlx::query("UPDATE graph.entity SET openers = NULL WHERE id = ANY($1)")
        .bind([ada, wes])
        .execute(w.t.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE graph.entity SET openers = '{meetings/meetings/crm.pii}' WHERE id = $1")
        .bind(bea)
        .execute(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(compare(&w).await, 3);
    open_through(
        &w,
        &[
            (ada, &["crm/crm/"]),
            (bea, &["crm/crm/"]),
            (wes, &["web-analytics/web/crm.pii"]),
        ],
    )
    .await;
    assert_eq!(
        (announced(&w, ada).await, announced(&w, wes).await),
        (seen.0, seen.1 + 1),
        "filling a contact only the CRM knows changes nobody's rights"
    );
}

/// Upgrade, rollback, the older release withdraws the source, upgrade again: until this process
/// has compared, the contact follows the CRM's rule, not the old copy.
#[tokio::test]
async fn rollback_never_widens() {
    use wrapt_core::principal::{
        DataClass, DataClassSet, Principal, PrincipalKind, Role, Scope, ScopeLevel, ScopeSet,
    };
    let w = world().await;
    let ada = w.web_person("web-analytics", "ada@known.example").await;
    // The older release: Web's statement goes, the CRM's comes, and no copy is told.
    for sql in [
        "UPDATE directory.identifier_assertion SET source_plugin = 'crm'",
        "UPDATE directory.person SET sources = '{crm}'",
    ] {
        sqlx::query(sql).execute(w.t.test.admin()).await.unwrap();
    }
    let gate = wrapt_app::plugin_gate::PluginGate::with_owners(vec![
        ("crm".to_owned(), "crm".to_owned()),
        ("web".to_owned(), "web-analytics".to_owned()),
    ]);
    let web_token = |off: Option<Vec<String>>| {
        let mut p = Principal::new(crate::support::MAYA, Role::Admin, PrincipalKind::Pat)
            .with_data_classes(DataClassSet::ALL)
            .with_scopes(
                [
                    Scope::Module {
                        module: "web".parse().unwrap(),
                        level: ScopeLevel::Read,
                    },
                    Scope::DataClass(DataClass::CrmPii),
                ]
                .into_iter()
                .collect::<ScopeSet>(),
            );
        p.sources_off = off;
        p
    };
    let sees = async |p: Principal| {
        let mut tx = Tx::begin(w.t.test.db(), Schema::parse("web").unwrap(), &w.cx)
            .await
            .unwrap();
        let graph = &w.t.app.platform.graph;
        !graph
            .entity_acl(&mut tx, &p, &[ada])
            .await
            .unwrap()
            .is_empty()
    };
    assert_eq!(
        copy(&w, ada).await.unwrap(),
        ["web-analytics/web/crm.pii"],
        "the old copy still names Web"
    );
    assert!(
        sees(web_token(Some(Vec::new()))).await,
        "a process that trusted it would show the contact to Web's readers"
    );
    assert!(!sees(web_token(gate.sources_off())).await);
    assert_eq!(compare(&w).await, 1);
    gate.contacts_compared();
    assert!(!sees(web_token(gate.sources_off())).await);
}
