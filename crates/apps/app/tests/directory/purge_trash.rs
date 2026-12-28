//! Purge survival, purge safeguards and the person trash after the flip (ADR-0126 sections 10 and
//! 11, plan DR5b tasks 7 and 8, design D9). A CRM purge keeps every person another installed
//! plugin still asserts; a legal hold, an open request or a pending Directory task that names a
//! CRM-asserted person blocks it; deleting a person in the CRM keeps the Directory person when
//! another plugin asserts it, and otherwise moves the 30-day trash rule to the Directory. A
//! Directory purged and enabled again starts like a fresh install. Needs
//! `WRAPT_TEST_DATABASE_URL`.

use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::{Schema, Tx};
use wrapt_directory::DriftMode;
use wrapt_directory_api::{AssertionMethod, CreationPolicy, EnsurePerson, OrganizationLink};
use wrapt_plugins_api::{PluginState, PluginsError, PluginsService, PurgeBlocker, PurgeCtx};
use wrapt_privacy_api::{
    Cutoffs, ExpireReport, Intake, LegalHolds, PrivacyCtx, PrivacyHandler, RequestSource,
    RequestType, SubjectIdentifiers, SubjectKind,
};
use wrapt_projects_api::DEFAULT_PROJECT_ID;
use wrapt_search_api::ProviderError;

use crate::merge::{W, force_state, world, world_with_files};

/// Asserts `email`'s person as the Web Analytics plugin (`ensure_person` finds the existing person
/// and adds the caller's assertion).
async fn web_asserts(w: &W, email: &str) {
    let writer = wrapt_app::modules::directory::writer_for(&w.t.app.platform, "web-analytics");
    let mut tx = Tx::begin(w.t.test.db(), Schema::parse("web").unwrap(), &w.cx)
        .await
        .unwrap();
    let out = writer
        .ensure_person(
            &mut tx,
            &EnsurePerson {
                project: DEFAULT_PROJECT_ID,
                email: email.to_owned(),
                display_name: Some("Ignored Name".to_owned()),
                policy: CreationPolicy::Always,
                method: AssertionMethod::Form,
                organization: OrganizationLink::None,
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(!out.person.expect("found").created, "an existing person");
}

async fn sources(w: &W, id: Uuid) -> Vec<String> {
    sqlx::query_scalar("SELECT unnest(sources) FROM directory.person WHERE id = $1 ORDER BY 1")
        .bind(id)
        .fetch_all(w.t.test.admin())
        .await
        .unwrap()
}

async fn dir_rows(w: &W, id: Uuid) -> i64 {
    w.count(&format!(
        "SELECT count(*) FROM directory.person WHERE id = '{id}'"
    ))
    .await
}

async fn dir_status(w: &W, id: Uuid) -> (String, bool) {
    sqlx::query_as("SELECT status, deleted_at IS NOT NULL FROM directory.person WHERE id = $1")
        .bind(id)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap()
}

async fn graph_state(w: &W, id: Uuid) -> String {
    sqlx::query_scalar("SELECT state FROM graph.entity WHERE id = $1")
        .bind(id)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap()
}

async fn documents(w: &W, id: Uuid) -> i64 {
    w.count(&format!(
        "SELECT count(*) FROM search.document WHERE entity_id = '{id}'"
    ))
    .await
}

async fn crm_rows(w: &W, id: Uuid) -> i64 {
    w.count(&format!(
        "SELECT count(*) FROM crm.person WHERE id = '{id}'"
    ))
    .await
}

async fn crm_purge(w: &W) -> Result<wrapt_plugins_api::PluginView, PluginsError> {
    force_state(&w.t, "crm", PluginState::Maintenance).await;
    w.t.app.platform.plugins.purge(&w.admin, "crm", "crm").await
}

async fn crm_blockers(w: &W) -> Vec<PurgeBlocker> {
    match crm_purge(w).await {
        Err(PluginsError::PurgeBlocked(b)) => b,
        other => panic!("expected a blocked purge, got {other:?}"),
    }
}

async fn indexed(w: &W) {
    w.drain().await;
}

#[tokio::test]
async fn crm_purge_keeps_person_web_knows() {
    let w = world().await;
    let (_, both) = w.person("Ada Both", "ada@both.example").await;
    let (_, only) = w.person("Bo Crmonly", "bo@only.example").await;
    web_asserts(&w, "ada@both.example").await;
    assert_eq!(sources(&w, both).await, ["crm", "web-analytics"]);
    indexed(&w).await;
    assert!(documents(&w, both).await > 0, "indexed before the purge");
    assert!(documents(&w, only).await > 0, "indexed before the purge");

    crm_purge(&w).await.unwrap();

    // The person Web knows survives, with Web as its only source and a live graph entity.
    assert_eq!(sources(&w, both).await, ["web-analytics"]);
    assert_eq!(dir_status(&w, both).await, ("active".to_owned(), false));
    assert_eq!(graph_state(&w, both).await, "active");
    assert_eq!(crm_rows(&w, both).await, 0, "the CRM's own rows are gone");
    assert_eq!(
        documents(&w, both).await,
        0,
        "the Directory indexes only what the CRM asserts"
    );
    assert_eq!(
        w.count(&format!(
            "SELECT count(*) FROM directory.identifier_assertion a \
             JOIN directory.identifier i ON i.id = a.identifier_id \
             WHERE i.entity_id = '{both}' AND a.source_plugin = 'crm'"
        ))
        .await,
        0
    );
    // The person only the CRM asserted is gone everywhere.
    assert_eq!(dir_rows(&w, only).await, 0);
    assert_eq!(graph_state(&w, only).await, "purged");
    assert_eq!(documents(&w, only).await, 0);
    assert_eq!(crm_rows(&w, only).await, 0);
    // No search document of the Directory's provider is left for a CRM-sourced record.
    assert_eq!(
        w.count("SELECT count(*) FROM search.document WHERE module IN ('crm', 'directory')")
            .await,
        0
    );
}

/// After the CRM is purged (nothing left to copy from or drift against) the Directory keeps
/// serving its callers: a Web form lead creates its person and a Directory-backed lookup finds the
/// surviving person (review finding M2: the purge clears the CRM's rules marker, which readiness
/// needs).
#[tokio::test]
async fn crm_purge_keeps_the_directory_serving() {
    use wrapt_app::modules::directory::seam::{ReadPath, campaigns_people_by_email};
    use wrapt_campaigns::ports::EmailLookup;

    let w = world().await;
    let (_, both) = w.person("Ada Both", "ada@both.example").await;
    web_asserts(&w, "ada@both.example").await;
    let p = &w.t.app.platform;
    let drift = wrapt_app::modules::directory::drift_checker(p);
    let backfill = wrapt_app::modules::crm::directory_backfill(p);
    assert!(backfill.run(&w.cx, 7, || false).await.unwrap().done);
    drift
        .check(&w.cx, wrapt_directory::DriftMode::Full)
        .await
        .unwrap();
    assert!(wrapt_app::modules::directory::gate(p).serves(&w.cx).await);

    crm_purge(&w).await.unwrap();

    let gate = wrapt_app::modules::directory::gate(p);
    assert!(
        gate.serves(&w.cx).await,
        "the Directory serves with the CRM purged"
    );
    // (1) A Web form lead for a new address creates its person through the Directory.
    let deps = wrapt_app::modules::web::deps(p);
    wrapt_web::hand_visitor_over(
        &deps,
        &w.cx,
        wrapt_crm_api::VisitorIdentified {
            event_id: Uuid::from_u128(901),
            namespace: "acme".to_owned(),
            email: "new@lead.example".to_owned(),
            name: Some("Nia Lead".to_owned()),
            via: wrapt_crm_api::IntakeVia::Form,
            company_hint: None,
            first_touch: None,
            last_touch: None,
            self_reported: None,
        },
        None,
    )
    .await
    .expect("the lead is not held");
    let lead: Vec<String> = sqlx::query_scalar(
        "SELECT unnest(p.sources) FROM directory.person p \
         JOIN directory.identifier i ON i.entity_id = p.id \
         WHERE i.kind = 'email' AND i.value_norm = 'new@lead.example' AND i.valid_to IS NULL",
    )
    .fetch_all(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(lead, ["web-analytics"]);
    // (2) A Directory-backed lookup finds the surviving person.
    let by_email = campaigns_people_by_email(p, ReadPath::Directory);
    match by_email.find(&w.cx, "ada@both.example").await.unwrap() {
        EmailLookup::Found(m) => assert_eq!(m.name, "Ada Both"),
        other => panic!("expected the surviving person, got {other:?}"),
    }
    assert_eq!(dir_status(&w, both).await, ("active".to_owned(), false));
}

/// A CRM purge keeps the Directory's domain rules (classifications, not personal data): a Web
/// form lead from a disposable domain still creates no person afterwards, a normal address does.
#[tokio::test]
async fn crm_purge_keeps_the_domain_rules() {
    let w = world().await;
    let (_, _both) = w.person("Ada Both", "ada@both.example").await;
    web_asserts(&w, "ada@both.example").await;
    let p = &w.t.app.platform;
    let drift = wrapt_app::modules::directory::drift_checker(p);
    let backfill = wrapt_app::modules::crm::directory_backfill(p);
    assert!(backfill.run(&w.cx, 7, || false).await.unwrap().done);
    drift
        .check(&w.cx, wrapt_directory::DriftMode::Full)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO directory.domain_rule (pattern, kind, source) \
         VALUES ('throwaway.example', 'disposable', 'manual') ON CONFLICT DO NOTHING",
    )
    .execute(w.t.test.admin())
    .await
    .unwrap();
    let before: i64 = sqlx::query_scalar("SELECT count(*) FROM directory.domain_rule")
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert!(before > 0);

    crm_purge(&w).await.unwrap();

    let after: i64 = sqlx::query_scalar("SELECT count(*) FROM directory.domain_rule")
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(after, before, "the domain rules survive a CRM purge");
    let deps = wrapt_app::modules::web::deps(p);
    for (n, email) in [(902u128, "x@throwaway.example"), (903, "ok@fine.example")] {
        wrapt_web::hand_visitor_over(
            &deps,
            &w.cx,
            wrapt_crm_api::VisitorIdentified {
                event_id: Uuid::from_u128(n),
                namespace: "acme".to_owned(),
                email: email.to_owned(),
                name: Some("Lead".to_owned()),
                via: wrapt_crm_api::IntakeVia::Form,
                company_hint: None,
                first_touch: None,
                last_touch: None,
                self_reported: None,
            },
            None,
        )
        .await
        .expect("the lead is not held");
    }
    let made = |email: &'static str| {
        let pool = w.t.test.admin().clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM directory.identifier \
                 WHERE kind = 'email' AND value_norm = $1 AND valid_to IS NULL",
            )
            .bind(email)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    assert_eq!(
        made("x@throwaway.example").await,
        0,
        "disposable: no person"
    );
    assert_eq!(
        made("ok@fine.example").await,
        1,
        "a normal address: a person"
    );
}

#[tokio::test]
async fn crm_purge_blocked_by_hold_on_directory_entity() {
    let w = world().await;
    let (key, _) = w.person("Hana Held", "hana@held.example").await;
    let hold =
        w.t.app
            .platform
            .privacy
            .place_hold(&w.admin, &key, "litigation")
            .await
            .unwrap();
    let blockers = crm_blockers(&w).await;
    assert!(
        blockers
            .iter()
            .any(|b| matches!(b, PurgeBlocker::LegalHold { count } if *count >= 1)),
        "{blockers:?}"
    );
    assert_eq!(w.count("SELECT count(*) FROM crm.person").await, 1);

    w.t.app
        .platform
        .privacy
        .release_hold(&w.admin, hold.id, "case closed")
        .await
        .unwrap();
    let view = crm_purge(&w).await.unwrap();
    assert_eq!(view.state, PluginState::Purged);
    assert_eq!(w.count("SELECT count(*) FROM crm.person").await, 0);
}

#[tokio::test]
async fn crm_purge_blocked_by_open_request_naming_directory_entity() {
    let w = world().await;
    w.person("Rae Requested", "rae@requested.example").await;
    let mut identifiers = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    identifiers.emails = vec!["rae@requested.example".to_owned()];
    let request =
        w.t.app
            .platform
            .privacy
            .intake(
                &w.admin,
                Intake {
                    request_type: RequestType::Access,
                    subject_kind: SubjectKind::ExternalPerson,
                    identifiers,
                    erase_mode: None,
                    source: RequestSource::Admin,
                    received_at: None,
                    notes: None,
                },
            )
            .await
            .unwrap()
            .id;
    // The request has fanned out: the CRM's own task is finished, the Directory's (which holds
    // the person's identifiers) is not.
    for (module, status) in [("crm", "done"), ("directory", "pending")] {
        sqlx::query(
            "INSERT INTO privacy.request_task (request_id, module, phase, status, updated_at) \
             VALUES ($1, $2, 1, $3, now())",
        )
        .bind(request)
        .bind(module)
        .bind(status)
        .execute(w.t.test.admin())
        .await
        .unwrap();
    }
    let blockers = crm_blockers(&w).await;
    assert!(
        blockers
            .iter()
            .any(|b| matches!(b, PurgeBlocker::OpenPrivacyRequest { count: 1 })),
        "{blockers:?}"
    );
    assert_eq!(w.count("SELECT count(*) FROM crm.person").await, 1);

    sqlx::query("UPDATE privacy.request_task SET status = 'done' WHERE request_id = $1")
        .bind(request)
        .execute(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(
        crm_purge(&w).await.unwrap().state,
        PluginState::Purged,
        "finished tasks do not block"
    );
}

pub(crate) async fn sweep(
    w: &W,
    handler: &dyn PrivacyHandler,
    module: &str,
    rule: &str,
    holds: LegalHolds,
    ahead_days: i64,
) -> ExpireReport {
    let now = w.cx.now();
    let before =
        Timestamp::from_jiff(now.as_jiff() + jiff::SignedDuration::from_hours(24 * ahead_days));
    let pcx = PrivacyCtx::system(module, w.t.clock.clone(), holds.clone(), None);
    handler
        .expire(
            &pcx,
            &Cutoffs {
                now,
                before: [(rule.to_owned(), before)].into(),
                holds,
            },
        )
        .await
        .unwrap()
}

pub(crate) fn crm_handler(w: &W) -> wrapt_crm::CrmPrivacyHandler {
    wrapt_crm::CrmPrivacyHandler::new(wrapt_app::modules::crm::privacy(&w.t.app.platform))
        .with_person_trash_days(30)
}

fn directory_handler(w: &W) -> wrapt_directory::DirectoryPrivacyHandler {
    wrapt_directory::DirectoryPrivacyHandler::new(w.t.test.db().clone())
        .with_graph(w.t.app.platform.graph.clone())
}

fn deleted_by(w: &W) -> Ctx {
    w.admin.clone()
}

#[tokio::test]
async fn crm_delete_with_other_source_keeps_person() {
    let w = world().await;
    let (key, id) = w.person("Ada Both", "ada@both.example").await;
    web_asserts(&w, "ada@both.example").await;

    wrapt_app::modules::crm::delete_created_person(&w.t.app.platform, &deleted_by(&w), &key)
        .await
        .unwrap();

    // The CRM row is trashed as today and gone from the CRM's lists.
    assert_eq!(
        w.count(&format!(
            "SELECT count(*) FROM crm.person WHERE id = '{id}' AND deleted_at IS NOT NULL"
        ))
        .await,
        1
    );
    assert!(w.crm.person(&w.admin, &key).await.is_err());
    // The Directory person stays active with Web as its source, and so does its graph entity.
    assert_eq!(sources(&w, id).await, ["web-analytics"]);
    assert_eq!(dir_status(&w, id).await, ("active".to_owned(), false));
    assert_eq!(graph_state(&w, id).await, "active");
    assert_eq!(
        w.count(&format!(
            "SELECT count(*) FROM directory.identifier_assertion a \
             JOIN directory.identifier i ON i.id = a.identifier_id \
             WHERE i.entity_id = '{id}' AND a.source_plugin = 'crm' AND a.valid_to IS NULL"
        ))
        .await,
        0,
        "the CRM's assertions are retracted"
    );

    // After the horizon the CRM's sweeper removes the CRM's rows; the Directory person stays.
    let report = sweep(
        &w,
        &crm_handler(&w),
        "crm",
        "crm.person_trash",
        LegalHolds::default(),
        1,
    )
    .await;
    assert_eq!(report.entries.iter().map(|e| e.deleted).sum::<u64>(), 1);
    assert_eq!(crm_rows(&w, id).await, 0);
    assert_eq!(sources(&w, id).await, ["web-analytics"]);
    assert_eq!(dir_status(&w, id).await, ("active".to_owned(), false));
    assert_eq!(graph_state(&w, id).await, "active");
}

#[tokio::test]
async fn trash_purge_moves_to_directory() {
    let w = world().await;
    let (key, id) = w.person("Bo Crmonly", "bo@only.example").await;
    let (held_key, held) = w.person("Hana Held", "hana@held.example").await;

    wrapt_app::modules::crm::delete_created_person(&w.t.app.platform, &deleted_by(&w), &key)
        .await
        .unwrap();
    wrapt_app::modules::crm::delete_created_person(&w.t.app.platform, &deleted_by(&w), &held_key)
        .await
        .unwrap();
    // The Directory's person is trashed, not gone.
    assert_eq!(dir_status(&w, id).await, ("trashed".to_owned(), true));
    assert_eq!(graph_state(&w, id).await, "deleted");

    // Before the horizon nothing is purged by either rule.
    for (handler, module, rule) in [
        (
            &directory_handler(&w) as &dyn PrivacyHandler,
            "directory",
            "directory.person_trash",
        ),
        (&crm_handler(&w), "crm", "crm.person_trash"),
    ] {
        sweep(&w, handler, module, rule, LegalHolds::default(), -1).await;
    }
    assert_eq!(dir_rows(&w, id).await, 1);
    assert_eq!(crm_rows(&w, id).await, 1);

    // A restore within the window brings the person back: the CRM's row is active again and
    // its copy (here the full re-copy a drift finding asks for) makes the Directory's person
    // active; the graph entity is restored with the row.
    sqlx::query("UPDATE crm.person SET deleted_at = NULL WHERE id = $1")
        .bind(held)
        .execute(w.t.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE graph.entity SET state = 'active' WHERE id = $1")
        .bind(held)
        .execute(w.t.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE directory.sync_state SET last_drift_full_at = now(), last_drift_count = 1")
        .execute(w.t.test.admin())
        .await
        .unwrap();
    wrapt_app::modules::crm::directory_backfill(&w.t.app.platform)
        .run(&w.cx, 0, || false)
        .await
        .unwrap();
    assert_eq!(dir_status(&w, held).await, ("active".to_owned(), false));
    assert_eq!(sources(&w, held).await, ["crm"]);

    // Past the horizon the Directory's rule purges its person, the graph entity and the
    // Directory's rows; the CRM's legacy rows are still there until its own rule runs.
    let report = sweep(
        &w,
        &directory_handler(&w),
        "directory",
        "directory.person_trash",
        LegalHolds::default(),
        1,
    )
    .await;
    assert_eq!(
        report
            .entries
            .iter()
            .filter(|e| e.rule == "directory.person_trash")
            .map(|e| e.deleted)
            .sum::<u64>(),
        1,
        "{report:?}"
    );
    assert_eq!(dir_rows(&w, id).await, 0);
    assert_eq!(graph_state(&w, id).await, "purged");
    assert_eq!(
        w.count(&format!(
            "SELECT count(*) FROM directory.identifier WHERE entity_id = '{id}'"
        ))
        .await,
        0
    );
    assert_eq!(crm_rows(&w, id).await, 1);
    sweep(
        &w,
        &crm_handler(&w),
        "crm",
        "crm.person_trash",
        LegalHolds::default(),
        1,
    )
    .await;
    assert_eq!(crm_rows(&w, id).await, 0);
    assert_eq!(dir_rows(&w, held).await, 1, "the restored person stays");
}

#[tokio::test]
async fn a_held_person_stays_in_the_directory_trash() {
    let w = world().await;
    let (key, id) = w.person("Hana Held", "hana@held.example").await;
    wrapt_app::modules::crm::delete_created_person(&w.t.app.platform, &deleted_by(&w), &key)
        .await
        .unwrap();
    let holds = LegalHolds::new([id]);
    sweep(
        &w,
        &directory_handler(&w),
        "directory",
        "directory.person_trash",
        holds.clone(),
        1,
    )
    .await;
    assert_eq!(dir_rows(&w, id).await, 1, "a held person stays");
    assert_eq!(graph_state(&w, id).await, "deleted");
    sweep(
        &w,
        &directory_handler(&w),
        "directory",
        "directory.person_trash",
        LegalHolds::default(),
        1,
    )
    .await;
    assert_eq!(dir_rows(&w, id).await, 0, "the next sweep purges it");
}

#[tokio::test]
async fn directory_search_indexes_nothing_the_crm_asserts_while_its_purge_fence_is_set() {
    let w = world().await;
    let (_, id) = w.person("Ada Both", "ada@both.example").await;
    let db = w.t.test.db().clone();
    let provider = wrapt_directory::search_provider(
        db.clone(),
        Some(wrapt_crm::search_facets(db.clone())),
        std::sync::Arc::new(w.t.app.platform.plugin_gate.clone()),
    );
    assert!(
        provider.documents(&w.cx, id).await.unwrap().is_some(),
        "indexed while no purge runs"
    );
    sqlx::query("UPDATE crm.purge_fence SET purging_since = now()")
        .execute(w.t.test.admin())
        .await
        .unwrap();
    assert!(
        provider.documents(&w.cx, id).await.unwrap().is_none(),
        "a delayed index operation must not rebuild the documents a purge deletes"
    );
    assert!(
        provider
            .list_ids(&w.cx, "person", None, 100)
            .await
            .unwrap()
            .is_empty()
    );
}

// ---- Purging a dependent plugin retracts its Directory source (ADR-0126 section 11, OD7 a) ----

async fn plugin_purge(w: &W, plugin: &str) {
    force_state(&w.t, plugin, PluginState::Maintenance).await;
    w.t.app
        .platform
        .plugins
        .purge(&w.admin, plugin, plugin)
        .await
        .unwrap();
}

/// Rows in `directory.*` that name `plugin` as a source anywhere.
async fn directory_traces(w: &W, plugin: &str) -> i64 {
    let mut total = 0;
    for table in ["person", "organization", "account"] {
        total += w
            .count(&format!(
                "SELECT count(*) FROM directory.{table} WHERE '{plugin}' = ANY(sources)"
            ))
            .await;
    }
    for table in ["identifier_assertion", "relation_assertion", "attribute"] {
        total += w
            .count(&format!(
                "SELECT count(*) FROM directory.{table} WHERE source_plugin = '{plugin}'"
            ))
            .await;
    }
    total
}

/// The legacy CRM rows of a person the Directory wrote (unadopted) or any CRM row at all.
async fn legacy_rows(w: &W, id: Uuid) -> i64 {
    w.count(&format!(
        "SELECT (SELECT count(*) FROM crm.person WHERE id = '{id}') \
         + (SELECT count(*) FROM crm.person_email WHERE person_id = '{id}') \
         + (SELECT count(*) FROM crm.affiliation WHERE person_id = '{id}')"
    ))
    .await
}

/// The person is gone from the Directory, the graph (purged) and the legacy CRM tables.
async fn assert_gone(w: &W, id: Uuid) {
    assert_eq!(dir_rows(w, id).await, 0, "the Directory row");
    assert_eq!(
        w.count(&format!(
            "SELECT (SELECT count(*) FROM directory.identifier WHERE entity_id = '{id}') \
             + (SELECT count(*) FROM directory.attribute WHERE entity_id = '{id}')"
        ))
        .await,
        0,
        "identifiers and attributes"
    );
    assert_eq!(graph_state(w, id).await, "purged", "the graph entity");
    assert_eq!(legacy_rows(w, id).await, 0, "the legacy CRM rows");
}

async fn dependent_retracts_its_source(plugin: &str) {
    // The Meetings purge deletes objects through Files, so its world has a store.
    let w = if plugin == "meetings" {
        world_with_files().await
    } else {
        world().await
    };
    let (_, shared) = w.person("Ada Shared", "ada@shared.example").await;
    web_asserts_as(&w, plugin, "ada@shared.example").await;
    let only = w.web_person(plugin, "wes@only.example").await;
    let mut both = vec!["crm".to_owned(), plugin.to_owned()];
    both.sort();
    let mut held = sources(&w, shared).await;
    held.sort();
    assert_eq!(held, both);
    assert_eq!(sources(&w, only).await, [plugin]);
    assert_eq!(
        w.count(&format!(
            "SELECT count(*) FROM crm.person WHERE id = '{only}' AND origin = 'directory'"
        ))
        .await,
        1,
        "an unadopted legacy row"
    );

    plugin_purge(&w, plugin).await;

    assert_eq!(directory_traces(&w, plugin).await, 0);
    assert_eq!(sources(&w, shared).await, ["crm"]);
    assert_eq!(graph_state(&w, shared).await, "active");
    assert_eq!(crm_rows(&w, shared).await, 1, "the CRM's own row stays");
    assert_gone(&w, only).await;
}

/// `ensure_person` as `plugin` for an existing person (adds its assertion).
async fn web_asserts_as(w: &W, plugin: &str, email: &str) -> Uuid {
    let writer = wrapt_app::modules::directory::writer_for(&w.t.app.platform, plugin);
    let schema = if plugin == "web-analytics" {
        "web"
    } else {
        plugin
    };
    let mut tx = Tx::begin(w.t.test.db(), Schema::parse(schema).unwrap(), &w.cx)
        .await
        .unwrap();
    let out = writer
        .ensure_person(
            &mut tx,
            &EnsurePerson {
                project: DEFAULT_PROJECT_ID,
                email: email.to_owned(),
                display_name: None,
                policy: CreationPolicy::Always,
                method: AssertionMethod::Form,
                organization: OrganizationLink::None,
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    out.person.expect("found").id
}

#[tokio::test]
async fn web_purge_deletes_its_source_and_the_people_only_web_knows() {
    dependent_retracts_its_source("web-analytics").await;
}

#[tokio::test]
async fn meetings_purge_retracts_its_source() {
    dependent_retracts_its_source("meetings").await;
}

#[tokio::test]
async fn campaigns_purge_retracts_its_source() {
    dependent_retracts_its_source("campaigns").await;
}

/// Whether some backend of the world's database waits for a lock of `locktype` (on `relation`
/// when given): a bounded poll of `pg_locks`, as the CRM's plugin tests do.
async fn lock_waited(w: &W, locktype: &str, relation: Option<&str>) -> bool {
    for _ in 0..200 {
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid \
             WHERE l.locktype = $1 AND NOT l.granted AND a.datname = current_database() \
             AND ($2::text IS NULL OR l.relation = $2::regclass)",
        )
        .bind(locktype)
        .bind(relation)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
        if n > 0 {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    false
}

/// A dependent plugin's purge meets the CRM's erasure of a person both assert: the erasure is
/// held at its first write (it holds the merge and erasure lock exclusively by then), the purge
/// waits for it and changes none of the plugin's Directory rows meanwhile, and both finish.
async fn a_purge_waits_for_an_erasure_in_flight(plugin: &str) {
    use wrapt_privacy_api::EraseMode;
    let w = if plugin == "meetings" {
        world_with_files().await
    } else {
        world().await
    };
    let (_, shared) = w.person("Ada Shared", "ada@shared.example").await;
    web_asserts_as(&w, plugin, "ada@shared.example").await;
    let before = directory_traces(&w, plugin).await;
    assert!(before > 0, "the plugin asserts the person");

    // Hold the erasure at its first write, after it took the lock exclusively.
    let mut gate = w.t.test.admin().begin().await.unwrap();
    sqlx::query("LOCK TABLE crm.erased_identifier IN SHARE MODE")
        .execute(&mut *gate)
        .await
        .unwrap();
    let handler = crm_handler(&w);
    let pcx = PrivacyCtx::system("crm", w.t.clock.clone(), LegalHolds::default(), None);
    let mut subject = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    subject.emails = vec!["ada@shared.example".to_owned()];
    let erase = tokio::spawn(async move { handler.erase(&pcx, &subject, EraseMode::Delete).await });
    assert!(
        lock_waited(&w, "relation", Some("crm.erased_identifier")).await,
        "the erasure reaches its first write"
    );
    force_state(&w.t, plugin, PluginState::Maintenance).await;
    let purge = {
        let (plugins, admin, plugin) = (
            w.t.app.platform.plugins.clone(),
            w.admin.clone(),
            plugin.to_owned(),
        );
        tokio::spawn(async move { plugins.purge(&admin, &plugin, &plugin).await })
    };
    assert!(
        lock_waited(&w, "advisory", None).await,
        "the purge waits for the erasure"
    );
    assert!(!purge.is_finished());
    assert_eq!(
        directory_traces(&w, plugin).await,
        before,
        "the plugin's Directory rows are unchanged while the erasure is in flight"
    );
    gate.commit().await.unwrap();
    erase.await.unwrap().expect("the erasure succeeds");
    purge.await.unwrap().expect("the purge succeeds");
    assert_eq!(dir_status(&w, shared).await.0, "erased");
    assert_eq!(directory_traces(&w, plugin).await, 0);
}

#[tokio::test]
async fn a_web_purge_waits_for_an_erasure_in_flight() {
    a_purge_waits_for_an_erasure_in_flight("web-analytics").await;
}

#[tokio::test]
async fn a_meetings_purge_waits_for_an_erasure_in_flight() {
    a_purge_waits_for_an_erasure_in_flight("meetings").await;
}

#[tokio::test]
async fn a_campaigns_purge_waits_for_an_erasure_in_flight() {
    a_purge_waits_for_an_erasure_in_flight("campaigns").await;
}

/// A deadlock inside `purge_source` is transient: the Web purge reruns its transaction and
/// completes on its first call (the rerun is Task 1's; this keeps it covered through the lock).
#[tokio::test]
async fn a_forced_deadlock_in_purge_source_is_rerun() {
    let w = world().await;
    let (_, shared) = w.person("Ada Shared", "ada@shared.example").await;
    web_asserts_as(&w, "web-analytics", "ada@shared.example").await;
    assert!(directory_traces(&w, "web-analytics").await > 0);
    wrapt_testkit::faults::raise_once(w.t.test.admin(), "directory.identifier_assertion", "40P01")
        .await
        .unwrap();
    plugin_purge(&w, "web-analytics").await;
    assert_eq!(directory_traces(&w, "web-analytics").await, 0);
    assert_eq!(sources(&w, shared).await, ["crm"]);
}

/// Two worlds, one per order: Web then the CRM, the CRM then Web. Either way nothing is left of
/// the people only these two plugins asserted, and the Web-only and CRM-only people alike.
#[tokio::test]
async fn purge_orders_web_then_crm_and_crm_then_web() {
    for web_first in [true, false] {
        let w = world().await;
        let (_, shared) = w.person("Ada Shared", "ada@shared.example").await;
        web_asserts_as(&w, "web-analytics", "ada@shared.example").await;
        let (_, crm_only) = w.person("Bo Crmonly", "bo@only.example").await;
        let web_only = w.web_person("web-analytics", "wes@only.example").await;

        if web_first {
            plugin_purge(&w, "web-analytics").await;
            assert_eq!(sources(&w, shared).await, ["crm"]);
            assert_eq!(graph_state(&w, shared).await, "active");
            plugin_purge(&w, "crm").await;
        } else {
            plugin_purge(&w, "crm").await;
            assert_eq!(sources(&w, shared).await, ["web-analytics"]);
            assert_eq!(graph_state(&w, shared).await, "active");
            plugin_purge(&w, "web-analytics").await;
        }

        for id in [shared, crm_only, web_only] {
            assert_gone(&w, id).await;
        }
        assert_eq!(directory_traces(&w, "web-analytics").await, 0);
        assert_eq!(directory_traces(&w, "crm").await, 0);
        assert_eq!(w.count("SELECT count(*) FROM directory.person").await, 0);
        assert_eq!(w.count("SELECT count(*) FROM crm.person").await, 0);
        assert_eq!(
            w.count(
                "SELECT count(*) FROM graph.entity WHERE state IN ('active', 'archived', 'deleted')"
            )
            .await,
            0,
            "no live graph entity is left"
        );
    }
}

// ---- A Directory purged and enabled again starts like a fresh install ----

/// Enables `plugin` through the plugins service and waits for its gate, which opens after the
/// plugin's enable step (the Directory's clears its purge fence).
async fn enable(w: &W, plugin: &str) {
    w.t.app
        .platform
        .plugins
        .enable(&w.admin, plugin)
        .await
        .unwrap();
    let gate = &w.t.app.platform.plugin_gate;
    for _ in 0..100 {
        if gate.module_enabled(plugin) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("the {plugin} gate did not open");
}

/// The people the app's search provider (the Directory's) lists for a rebuild, or its wait for
/// the copy.
async fn listed_people(w: &W) -> Result<Vec<Uuid>, ProviderError> {
    w.t.app
        .platform
        .search_providers
        .by_kind("person")
        .expect("a person search provider")
        .list_ids(&w.cx, "person", None, 1000)
        .await
}

/// The copy from the CRM completes, then the Directory's purge handler deletes its rows and the
/// Directory and the CRM are enabled again through the plugins service. The service purges the
/// Directory only after the CRM and never enables a purged plugin (ADR-0126 section 11), so the
/// handler runs with the Directory in `maintenance`, where a purge whose last step failed leaves
/// it and from where an admin may enable it; the CRM, switched off by the cascade, stands for a
/// CRM installed again.
async fn purged_and_enabled_again(w: &W) {
    let copy = wrapt_app::modules::crm::directory_backfill(&w.t.app.platform);
    assert!(copy.run(&w.cx, 50, || false).await.unwrap().done);
    force_state(&w.t, "crm", PluginState::Disabled).await;
    force_state(&w.t, "directory", PluginState::Maintenance).await;
    let handler =
        w.t.app
            .platform
            .plugin_purges
            .get("directory")
            .expect("a Directory purge handler");
    handler
        .purge(PurgeCtx {
            plugin: "directory",
            cx: &w.admin,
        })
        .await
        .unwrap();
    assert_eq!(
        w.count("SELECT count(*) FROM directory.sync_state").await,
        0,
        "the purge deletes the progress row with the other rows"
    );
    enable(w, "directory").await;
    enable(w, "crm").await;
}

/// After the purge the copy runs from the start and completes (the CRM's own cursors still say
/// it was complete), the search provider waits only until then, and the Directory serves again.
#[tokio::test]
async fn directory_purged_and_enabled_again_copies_the_crm_from_the_start() {
    let w = world().await;
    purged_and_enabled_again(&w).await;
    let (_, ada) = w.person("Ada Fresh", "ada@fresh.example").await;
    assert!(
        matches!(listed_people(&w).await, Err(ProviderError::Retryable(_))),
        "search waits while the copy is not complete"
    );

    let copy = wrapt_app::modules::crm::directory_backfill(&w.t.app.platform);
    let copied = copy.run(&w.cx, 50, || false).await;
    let listed = listed_people(&w).await;
    assert!(
        copied.as_ref().is_ok_and(|p| p.done),
        "the copy runs from the start and completes: {copied:?} (search: {listed:?})"
    );
    assert!(
        listed.as_ref().is_ok_and(|ids| ids.contains(&ada)),
        "search lists the copied person: {listed:?}"
    );
    let drift = wrapt_app::modules::directory::drift_checker(&w.t.app.platform);
    assert_eq!(drift.check(&w.cx, DriftMode::Full).await.unwrap().drift, 0);
    assert!(
        wrapt_app::modules::directory::gate(&w.t.app.platform)
            .serves(&w.cx)
            .await,
        "the Directory serves again"
    );
}

/// The first drift check after the purge runs and records itself, before any copy wrote the
/// progress row again.
#[tokio::test]
async fn drift_check_after_a_directory_purge_records_its_run() {
    let w = world().await;
    purged_and_enabled_again(&w).await;
    let drift = wrapt_app::modules::directory::drift_checker(&w.t.app.platform);
    let report = drift.check(&w.cx, DriftMode::Full).await;
    assert!(report.is_ok(), "{report:?}");
    assert_eq!(
        w.count(
            "SELECT count(*) FROM directory.sync_state \
             WHERE last_drift_full_at IS NOT NULL AND backfill_completed_at IS NULL"
        )
        .await,
        1,
        "the run is recorded; the copy is still to run"
    );
}
