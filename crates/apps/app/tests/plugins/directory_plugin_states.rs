//! The Directory as a foundation plugin through the composed app (ADR-0126 sections 1, 10 and
//! 11, plan DR3 tasks 10 and 11): switching it off takes the CRM with it and keeps the data,
//! its privacy handler and the held drift job in maintenance, its purge is refused while the CRM
//! holds data and afterwards deletes every row but the fence, and the CRM's own purge clears the
//! mirror. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::support;

use serde_json::{Value, json};
use support::integrations::Api;
use support::{MAYA, TestApp, session_cx};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::principal::Role;
use wrapt_plugins_api::{
    CascadeRequest, PluginChangeRequest, PluginState, PluginsError, PluginsService,
};
use wrapt_privacy_api::{EraseMode, LegalHolds, PrivacyCtx, SubjectIdentifiers, SubjectKind};

const EMAIL: &str = "mara@kestrel.example";

fn admin(t: &TestApp) -> Ctx {
    session_cx(t, MAYA, Role::Admin, 0)
}

async fn count(t: &TestApp, sql: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

async fn state_of(t: &TestApp, id: &str) -> String {
    sqlx::query_scalar("SELECT state FROM plugins.plugin WHERE id = $1")
        .bind(id)
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

async fn force_state(t: &TestApp, id: &str, state: PluginState) {
    sqlx::query("UPDATE plugins.plugin SET state = $2 WHERE id = $1")
        .bind(id)
        .bind(state.as_str())
        .execute(t.test.admin())
        .await
        .unwrap();
    t.app
        .platform
        .plugin_gate
        .refresh(&t.app.platform.plugins)
        .await
        .unwrap();
}

async fn ok(api: &Api, verb: &str, uri: &str, body: Option<Value>, want: u16) -> Value {
    let (status, _, body) = api.call(Some(&api.maya), verb, uri, body.as_ref()).await;
    assert_eq!(status, want, "{verb} {uri}: {body}");
    body
}

/// The company `C-1` with a domain and the person `P-1` with an address, both copied into the
/// Directory by the CRM.
async fn world() -> Api {
    let api = Api::new_with_files(&[]).await;
    let t = &api.t;
    t.app
        .platform
        .identity
        .grant_data_class(
            &session_cx(t, MAYA, Role::Admin, 60),
            wrapt_identity::GrantTarget::User(MAYA),
            wrapt_core::principal::DataClass::CrmPii,
            "support",
            None,
        )
        .await
        .unwrap();
    let company = json!({"name": "Kestrel Robotics", "domains": ["kestrel.example"]});
    ok(&api, "POST", "/api/v1/companies", Some(company), 201).await;
    let person =
        json!({"full_name": "Mara Example", "emails": [{"email": EMAIL, "primary": true}]});
    ok(&api, "POST", "/api/v1/people", Some(person), 201).await;
    assert_eq!(count(t, "SELECT count(*) FROM directory.person").await, 1);
    assert_eq!(
        count(t, "SELECT count(*) FROM directory.organization").await,
        1
    );
    api
}

async fn directory_rows(t: &TestApp) -> Vec<(String, i64)> {
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = 'directory' AND table_name NOT LIKE '\\_%' \
           AND table_name <> 'purge_fence' ORDER BY table_name",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap();
    let mut left = Vec::new();
    for table in tables {
        let n = count(t, &format!("SELECT count(*) FROM directory.{table}")).await;
        if n > 0 {
            left.push((table, n));
        }
    }
    left
}

#[tokio::test]
async fn directory_disable_cascades_to_the_crm_and_keeps_the_data() {
    let api = world().await;
    let t = &api.t;
    let plugins = &t.app.platform.plugins;
    // Without the chain the Directory cannot be switched off while the CRM needs it.
    assert!(matches!(
        plugins.disable(&admin(t), "directory").await,
        Err(PluginsError::RequiredBy(_))
    ));
    let view = plugins
        .disable_with(
            &admin(t),
            "directory",
            &PluginChangeRequest {
                cascade: Some(CascadeRequest {
                    expected: vec![
                        "campaigns".to_owned(),
                        "crm".to_owned(),
                        "meetings".to_owned(),
                        "product-analytics".to_owned(),
                        "revenue".to_owned(),
                        "web-analytics".to_owned(),
                    ],
                }),
            },
        )
        .await
        .unwrap();
    assert_eq!(view.state, PluginState::Disabled);
    assert_eq!(state_of(t, "directory").await, "disabled");
    assert_eq!(state_of(t, "crm").await, "disabled");
    assert_eq!(state_of(t, "campaigns").await, "disabled");
    assert_eq!(state_of(t, "meetings").await, "disabled");
    assert_eq!(state_of(t, "revenue").await, "disabled");
    // Web Analytics and Product Analytics require the Directory since release R2 (ADR-0126
    // section 11): they go down with it.
    assert_eq!(state_of(t, "web-analytics").await, "disabled");
    assert_eq!(state_of(t, "product-analytics").await, "disabled");
    let from: Option<String> =
        sqlx::query_scalar("SELECT cascade_from FROM plugins.plugin WHERE id = 'crm'")
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    assert_eq!(from.as_deref(), Some("directory"));
    // The data stays in both schemas.
    assert_eq!(count(t, "SELECT count(*) FROM crm.person").await, 1);
    assert_eq!(count(t, "SELECT count(*) FROM directory.person").await, 1);
    assert_eq!(
        count(t, "SELECT count(*) FROM directory.identifier").await,
        2
    );
}

#[tokio::test]
async fn directory_maintenance_keeps_privacy_and_holds_the_drift_job() {
    let api = world().await;
    let t = &api.t;
    let gate = &t.app.platform.plugin_gate;
    // The drift checker reads the CRM: held while the CRM is not enabled.
    assert!(gate.job_runs("directory.drift_check"));
    force_state(t, "crm", PluginState::Disabled).await;
    assert!(!gate.job_runs("directory.drift_check"));
    force_state(t, "directory", PluginState::Maintenance).await;
    assert!(!gate.job_runs("directory.drift_check"));
    assert!(!gate.job_runs("crm.directory_backfill"));

    // The privacy handler still finds, exports and erases.
    let handler = t
        .app
        .platform
        .privacy
        .registry()
        .unwrap()
        .handler("directory")
        .expect("a Directory privacy handler");
    let cx = PrivacyCtx::system("directory", t.clock.clone(), LegalHolds::empty(), None);
    let mut who = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    who.emails = vec![EMAIL.to_owned()];
    assert!(!handler.find(&cx, &who).await.unwrap().is_empty());
    assert!(handler.export(&cx, &who).await.unwrap().row_count() > 0);
    handler.erase(&cx, &who, EraseMode::Delete).await.unwrap();
    let status: String = sqlx::query_scalar("SELECT status FROM directory.person")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(status, "erased");
}

#[tokio::test]
async fn directory_purge_waits_for_the_crm_and_keeps_only_the_fence() {
    let api = world().await;
    let t = &api.t;
    let plugins = &t.app.platform.plugins;
    force_state(t, "directory", PluginState::Maintenance).await;
    // The CRM is still installed with its data: the Directory's purge is refused.
    match plugins.purge(&admin(t), "directory", "directory").await {
        Err(PluginsError::DependentsNotPurged(list)) => {
            assert_eq!(
                list,
                [
                    "campaigns",
                    "crm",
                    "meetings",
                    "product-analytics",
                    "revenue",
                    "web-analytics"
                ]
            );
        }
        other => panic!("expected plugin_dependents_not_purged, got {other:?}"),
    }
    assert_eq!(count(t, "SELECT count(*) FROM directory.person").await, 1);

    // After the CRM's purge (which clears its mirror) the Directory's purge deletes the rest.
    for dependent in [
        "campaigns",
        "crm",
        "meetings",
        "product-analytics",
        "revenue",
        "web-analytics",
    ] {
        force_state(t, dependent, PluginState::Maintenance).await;
        plugins
            .purge(&admin(t), dependent, dependent)
            .await
            .unwrap();
    }
    // Something the CRM did not assert stays until the Directory's own purge.
    sqlx::query(
        "INSERT INTO directory.domain_rule (pattern, kind, source) VALUES ('mail.example', 'free_mail', 'test')",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
    let graph = count(t, "SELECT count(*) FROM graph.entity").await;
    let tombstones = count(t, "SELECT count(*) FROM privacy.tombstone").await;
    let view = plugins
        .purge(&admin(t), "directory", "directory")
        .await
        .unwrap();
    assert_eq!(view.state, PluginState::Purged);
    assert_eq!(state_of(t, "directory").await, "purged");
    assert_eq!(directory_rows(t).await, Vec::<(String, i64)>::new());
    // The fence row and the schema with its history stay.
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM directory.purge_fence WHERE purging_since IS NOT NULL"
        )
        .await,
        1
    );
    assert!(count(t, "SELECT count(*) FROM directory._sqlx_migrations").await > 0);
    // Graph tombstones and the privacy ledger are not the Directory's to delete.
    assert_eq!(count(t, "SELECT count(*) FROM graph.entity").await, graph);
    assert_eq!(
        count(t, "SELECT count(*) FROM privacy.tombstone").await,
        tombstones
    );
    // Run again: the handler finishes with nothing to do.
    let handler = t
        .app
        .platform
        .plugin_purges
        .get("directory")
        .expect("a Directory purge handler");
    let cx = admin(t);
    for _ in 0..2 {
        handler
            .purge(wrapt_plugins_api::PurgeCtx {
                plugin: "directory",
                cx: &cx,
            })
            .await
            .unwrap();
    }
    assert_eq!(directory_rows(t).await, Vec::<(String, i64)>::new());
}

#[tokio::test]
async fn crm_purge_clears_directory_mirror() {
    let api = world().await;
    let t = &api.t;
    assert!(
        count(
            t,
            "SELECT count(*) FROM directory.identifier_assertion WHERE source_plugin = 'crm'"
        )
        .await
            > 0
    );
    force_state(t, "crm", PluginState::Maintenance).await;
    t.app
        .platform
        .plugins
        .purge(&admin(t), "crm", "crm")
        .await
        .unwrap();
    // No assertion of the CRM remains and the entities with no source are gone.
    for table in ["identifier_assertion", "relation_assertion", "attribute"] {
        assert_eq!(
            count(
                t,
                &format!("SELECT count(*) FROM directory.{table} WHERE source_plugin = 'crm'")
            )
            .await,
            0,
            "{table}"
        );
    }
    for table in [
        "person",
        "organization",
        "account",
        "identifier",
        "relation",
    ] {
        assert_eq!(
            count(t, &format!("SELECT count(*) FROM directory.{table}")).await,
            0,
            "{table}"
        );
    }
    // The Directory itself is untouched: still enabled, schema and fence intact.
    assert_eq!(state_of(t, "directory").await, "enabled");
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM directory.purge_fence WHERE purging_since IS NULL"
        )
        .await,
        1
    );
}

/// Web Analytics asserts the person and the company the CRM created, as `ensure_person` and a
/// company signal would: the Directory rows get a second source. Only the CRM may write whole
/// records, so the test admits Web Analytics to that first.
async fn web_asserts_everything(t: &TestApp) {
    use wrapt_directory_api::DirectoryReads;
    let reader = wrapt_directory::DirectoryReader::new(t.test.db().clone());
    let cx = Ctx::system("directory.tests", t.clock.clone());
    let person: Uuid = sqlx::query_scalar("SELECT id FROM directory.person")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    let company: Uuid = sqlx::query_scalar("SELECT id FROM directory.organization")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    let person = reader.person(&cx, person).await.unwrap().unwrap();
    let company = reader.organization(&cx, company).await.unwrap().unwrap();
    let writer = wrapt_app::modules::directory::writer_for(&t.app.platform, "web-analytics");
    sqlx::query("SELECT directory_api_v1._admit('harness_web', true)")
        .execute(t.test.admin())
        .await
        .unwrap();
    let mut tx = wrapt_db::Tx::begin(t.test.db(), wrapt_db::Schema::parse("web").unwrap(), &cx)
        .await
        .unwrap();
    writer.upsert_person(&mut tx, &person.row).await.unwrap();
    writer
        .upsert_organization(&mut tx, &company.row)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn directory_purge_purges_the_graph_entities_outbox_and_documents_it_owns() {
    let api = world().await;
    let t = &api.t;
    let plugins = &t.app.platform.plugins;
    web_asserts_everything(t).await;
    for dependent in [
        "campaigns",
        "crm",
        "meetings",
        "product-analytics",
        "revenue",
        "web-analytics",
    ] {
        force_state(t, dependent, PluginState::Maintenance).await;
        plugins
            .purge(&admin(t), dependent, dependent)
            .await
            .unwrap();
    }
    // Web Analytics was the last source of the person and the company: its purge retracted
    // them with their graph entities (ADR-0126 section 11).
    assert_eq!(count(t, "SELECT count(*) FROM directory.person").await, 0);
    assert_eq!(
        count(t, "SELECT count(*) FROM directory.organization").await,
        0
    );
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM graph.entity WHERE module = 'directory' AND state = 'active'"
        )
        .await,
        0
    );
    assert!(
        count(
            t,
            "SELECT count(*) FROM events.outbox WHERE module = 'directory' AND feed_seq IS NULL"
        )
        .await
            > 0,
        "undelivered Directory events"
    );
    sqlx::query(
        "INSERT INTO search.document (doc_id, entity_id, ref, module, kind, part, title, \
         visibility, updated_at, source_version, doc_sha256) \
         SELECT gen_random_uuid(), id, 'P-' || number, 'directory', 'person', 'main', 'Survivor', \
                'org', now(), 1, '\\x00'::bytea FROM graph.entity WHERE module = 'directory' LIMIT 1",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
    let tombstones = count(t, "SELECT count(*) FROM privacy.tombstone").await;
    let graph_rows = count(t, "SELECT count(*) FROM graph.entity").await;

    force_state(t, "directory", PluginState::Maintenance).await;
    plugins
        .purge(&admin(t), "directory", "directory")
        .await
        .unwrap();

    assert_eq!(directory_rows(t).await, Vec::<(String, i64)>::new());
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM graph.entity \
             WHERE module = 'directory' AND state NOT IN ('purged', 'erased')"
        )
        .await,
        0,
        "no live graph entity"
    );
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM events.outbox WHERE module = 'directory' AND feed_seq IS NULL"
        )
        .await,
        0
    );
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM search.document WHERE module = 'directory'"
        )
        .await,
        0
    );
    // Tombstones and reserved numbers stay.
    assert_eq!(
        count(t, "SELECT count(*) FROM graph.entity").await,
        graph_rows
    );
    assert_eq!(
        count(t, "SELECT count(*) FROM privacy.tombstone").await,
        tombstones
    );
}

/// An installation made before release R2 may have the Directory off (with the CRM, Revenue,
/// Meetings and Campaigns cascaded off from it) while Web Analytics and Product Analytics are on,
/// because R1 did not make them require it. A restart on R2 changes nothing for it by itself: no
/// plugin state moves at boot, by the gate refresh or by a reconcile job; no data is dropped; a
/// Web form lead keeps waiting. Only a later administrator action may cascade.
#[tokio::test]
async fn existing_install_with_the_directory_off_keeps_web_and_product_analytics_on() {
    let api = world().await;
    let t = &api.t;
    let cx = Ctx::system("r1-install.tests", t.clock.clone());
    // The R1 shape, written directly: the R2 service would cascade Web and Product Analytics.
    for id in ["crm", "revenue", "meetings", "campaigns"] {
        sqlx::query(
            "UPDATE plugins.plugin SET state = 'disabled', cascade_from = 'directory' WHERE id = $1",
        )
        .bind(id)
        .execute(t.test.admin())
        .await
        .unwrap();
    }
    sqlx::query(
        "UPDATE plugins.plugin SET state = 'disabled', cascade_from = NULL WHERE id = 'directory'",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
    async fn plugin_rows(t: &TestApp) -> Vec<(String, String, Option<String>)> {
        sqlx::query_as("SELECT id, state, cascade_from FROM plugins.plugin ORDER BY id")
            .fetch_all(t.test.admin())
            .await
            .unwrap()
    }
    async fn data_counts(t: &TestApp) -> (Vec<(String, i64)>, i64) {
        (
            directory_rows(t).await,
            count(t, "SELECT count(*) FROM crm.person").await,
        )
    }
    let before = plugin_rows(t).await;
    for id in ["web-analytics", "product-analytics"] {
        assert!(
            before
                .iter()
                .any(|(p, s, c)| p == id && s == "enabled" && c.is_none()),
            "{id} is enabled: {before:?}"
        );
    }

    // What a restart does: the gate is rebuilt from the database, the platform sync runs and
    // every due job (every reconcile kind, `web.crm_intake`) runs once.
    t.app
        .platform
        .plugin_gate
        .refresh(&t.app.platform.plugins)
        .await
        .unwrap();
    // A Web form lead waits: the Directory is off, so it is neither created nor dropped.
    let deps = wrapt_app::modules::web::deps(&t.app.platform);
    let held = wrapt_web::hand_visitor_over(
        &deps,
        &cx,
        wrapt_crm_api::VisitorIdentified {
            event_id: Uuid::from_u128(77),
            namespace: "acme".to_owned(),
            email: "lead@waiting.example".to_owned(),
            name: Some("Lia Waiting".to_owned()),
            via: wrapt_crm_api::IntakeVia::Form,
            company_hint: None,
            first_touch: None,
            last_touch: None,
            self_reported: None,
        },
        None,
    )
    .await;
    assert!(
        matches!(held, Err(wrapt_jobs::JobError::Snooze(_))),
        "the lead is held: {held:?}"
    );
    let counts = data_counts(t).await;
    wrapt_testkit::jobs::drain_until_idle(
        &t.app.jobs,
        &t.app.platform.db,
        wrapt_testkit::jobs::DrainOptions::new(),
    )
    .await
    .unwrap();

    assert_eq!(plugin_rows(t).await, before, "no plugin state changed");
    assert_eq!(data_counts(t).await, counts, "no data was dropped");
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM directory.identifier WHERE value_norm = 'lead@waiting.example'"
        )
        .await,
        0,
        "the waiting lead created no person"
    );
    // Web Analytics and Product Analytics still answer.
    for route in ["/api/v1/web/properties", "/api/v1/product/dashboards"] {
        let (status, _, body) = api.call(Some(&api.maya), "GET", route, None).await;
        assert_ne!(body["module_code"], "plugin_unavailable", "{route}: {body}");
        assert!(status < 500, "{route}: {status} {body}");
    }
}
