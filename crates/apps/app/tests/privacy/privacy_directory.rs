//! The Directory's C15 handler through the composed app (ADR-0126 section 10, plan DR3 task
//! 10): an erasure request reaches the Directory and the CRM, the export lists the person's
//! identifiers with the plugin that asserted each, and the handler answers while the Directory
//! is `disabled`, in `maintenance` and after its purge. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::support;

use std::sync::Arc;

use serde_json::{Value, json};
use support::people::{fetch, login, scopeguard, start_leader};
use support::privacy::PrivacyApi;
use support::{MAYA, body_json, send, session_cx};
use wrapt_core::Ctx;
use wrapt_core::principal::{DataClass, Role};
use wrapt_core::time::Clock;
use wrapt_plugins_api::{PluginState, PluginsService};
use wrapt_privacy_api::{
    EraseMode, LegalHolds, PrivacyCtx, PrivacyHandler, SubjectIdentifiers, SubjectKind,
};

const EMAIL: &str = "juno.park@client.example";
const REQUESTS: &str = "/api/v1/admin/privacy/requests";

fn subject(email: &str) -> SubjectIdentifiers {
    let mut s = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    s.emails = vec![email.to_owned()];
    s
}

fn system(p: &PrivacyApi) -> PrivacyCtx {
    let clock: Arc<dyn Clock> = p.t().clock.clone();
    PrivacyCtx::system("directory", clock, LegalHolds::empty(), None)
}

fn handler(p: &PrivacyApi) -> Arc<dyn PrivacyHandler> {
    p.t()
        .app
        .platform
        .privacy
        .registry()
        .unwrap()
        .handler("directory")
        .expect("the Directory registers a privacy handler")
}

/// Juno Park as a CRM person with one email address, created through the REST API. The CRM
/// copies her into the Directory in the same transaction.
async fn juno(p: &PrivacyApi) {
    p.t()
        .app
        .platform
        .identity
        .grant_data_class(
            &session_cx(p.t(), MAYA, Role::Admin, 60),
            wrapt_identity::GrantTarget::User(MAYA),
            DataClass::CrmPii,
            "support",
            None,
        )
        .await
        .unwrap();
    let response = send(
        &p.api.app,
        p.api.maya.request(
            "POST",
            "/api/v1/people",
            Some(json!({"full_name": "Juno Park", "emails": [{"email": EMAIL}]})),
        ),
        None,
    )
    .await;
    let status = response.status().as_u16();
    let body = body_json(response).await;
    assert_eq!(status, 201, "{body}");
}

async fn count(p: &PrivacyApi, sql: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_one(p.t().test.admin())
        .await
        .unwrap()
}

async fn force_state(p: &PrivacyApi, id: &str, state: PluginState) {
    sqlx::query("UPDATE plugins.plugin SET state = $2 WHERE id = $1")
        .bind(id)
        .bind(state.as_str())
        .execute(p.t().test.admin())
        .await
        .unwrap();
    p.t()
        .app
        .platform
        .plugin_gate
        .refresh(&p.t().app.platform.plugins)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn erasure_reaches_directory_and_crm() {
    let p = PrivacyApi::new().await;
    let (_http, stop) = start_leader(&p);
    let _guard = scopeguard(stop);
    juno(&p).await;
    assert_eq!(
        count(
            &p,
            "SELECT count(*) FROM directory.person WHERE status = 'active'"
        )
        .await,
        1,
        "the CRM copied the person"
    );

    let made = send(
        &p.api.app,
        p.api.maya.request(
            "POST",
            REQUESTS,
            Some(json!({
                "request_type": "erasure",
                "subject_kind": "external_person",
                "erase_mode": "delete",
                "identifiers": {"emails": [EMAIL], "names": ["Juno Park"]},
                "notes": "Asked by the person",
            })),
        ),
        None,
    )
    .await;
    assert_eq!(made.status().as_u16(), 200);
    let made = body_json(made).await;
    let id = made["id"].as_str().unwrap().to_owned();
    let verify = format!("{REQUESTS}/{id}:verify");
    let response = send(&p.api.app, p.api.maya.request("POST", &verify, None), None).await;
    assert_eq!(response.status().as_u16(), 200);

    let mut detail = Value::Null;
    let mut status = String::new();
    for _ in 0..8 {
        p.drain().await;
        let who = login(&p, MAYA).await;
        detail = fetch(&p, &who, &format!("{REQUESTS}/{id}")).await;
        status = detail["request"]["status"].as_str().unwrap().to_owned();
        if status == "completed" {
            break;
        }
        p.advance_days(1);
    }
    assert_eq!(status, "completed", "{}", detail["tasks"]);
    // The Directory had a task of its own, and it finished.
    let tasks = detail["tasks"].as_array().unwrap();
    let task = tasks
        .iter()
        .find(|t| t["module"] == "directory")
        .unwrap_or_else(|| panic!("no task for the Directory: {tasks:?}"));
    assert_eq!(task["status"], "done", "{task}");

    // The CRM person and the Directory entity are both erased, with no value left.
    let crm: (String, Option<String>) = sqlx::query_as("SELECT status, full_name FROM crm.person")
        .fetch_one(p.t().test.admin())
        .await
        .unwrap();
    assert_eq!(crm, ("erased".to_owned(), None));
    let dir: (String, Option<String>) =
        sqlx::query_as("SELECT status, display_name FROM directory.person")
            .fetch_one(p.t().test.admin())
            .await
            .unwrap();
    assert_eq!(dir, ("erased".to_owned(), None));
    assert_eq!(
        count(&p, "SELECT count(*) FROM directory.identifier").await,
        0
    );
    assert_eq!(
        count(&p, "SELECT count(*) FROM directory.identifier_assertion").await,
        0
    );
}

#[tokio::test]
async fn directory_export_lists_identifiers_with_sources() {
    let p = PrivacyApi::new().await;
    juno(&p).await;
    let h = handler(&p);
    assert_eq!(h.module(), "directory");
    let cx = system(&p);

    // Found by the address (as typed, any case) and by the person's reference.
    let found = h
        .find(&cx, &subject("Juno.Park@client.example"))
        .await
        .unwrap();
    let of = |store: &str| found.iter().find(|f| f.store == store).map(|f| f.count);
    assert_eq!(of("directory.person"), Some(1), "{found:?}");
    assert_eq!(of("directory.identifier"), Some(1), "{found:?}");
    assert_eq!(of("directory.identifier_assertion"), Some(1), "{found:?}");
    let number: i64 = count(&p, "SELECT number FROM directory.person").await;
    let mut by_ref = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    by_ref.person_refs = vec![format!("P-{number}")];
    assert_eq!(h.find(&cx, &by_ref).await.unwrap(), found);
    // An address nobody has finds nothing.
    assert!(
        h.find(&cx, &subject("nobody@client.example"))
            .await
            .unwrap()
            .is_empty()
    );

    let export = h.export(&cx, &subject(EMAIL)).await.unwrap();
    assert_eq!(export.module, "directory");
    let section = |store: &str| {
        export
            .sections
            .iter()
            .find(|s| s.store == store)
            .unwrap_or_else(|| panic!("no {store} section: {:?}", export.sections))
    };
    let person = section("directory.person");
    assert_eq!(person.rows.len(), 1);
    assert_eq!(person.rows[0].data["display_name"], "Juno Park");
    let identifiers = section("directory.identifier");
    assert_eq!(identifiers.rows.len(), 1);
    let row = &identifiers.rows[0].data;
    assert_eq!(row["kind"], "email");
    assert_eq!(row["value"], EMAIL);
    // Each identifier names the plugin that asserted it, and nothing else of that plugin.
    assert_eq!(row["sources"], json!(["crm"]), "{row}");
    for section in &export.sections {
        for row in &section.rows {
            let acl = row
                .acl
                .as_ref()
                .expect("every Directory row carries an ACL");
            assert_eq!(acl.data_classes, [DataClass::CrmPii], "{}", section.store);
        }
    }
}

/// The handler finds, exports and erases whatever the plugin state: it is exempt from the gate.
async fn handler_works_in(state: PluginState) {
    let p = PrivacyApi::new().await;
    juno(&p).await;
    force_state(&p, "directory", state).await;
    let h = handler(&p);
    let cx = system(&p);
    let s = subject(EMAIL);

    let found = h.find(&cx, &s).await.unwrap();
    assert!(
        found
            .iter()
            .any(|f| f.store == "directory.person" && f.count == 1),
        "{found:?}"
    );
    let export = h.export(&cx, &s).await.unwrap();
    assert!(export.row_count() >= 2, "{export:?}");

    // The erasure touches only the Directory: the CRM person is untouched by this handler.
    let report = h.erase(&cx, &s, EraseMode::Delete).await.unwrap();
    assert!(
        report.entries.iter().any(|e| e.store == "directory.person"),
        "{report:?}"
    );
    let dir: (String, Option<String>) =
        sqlx::query_as("SELECT status, display_name FROM directory.person")
            .fetch_one(p.t().test.admin())
            .await
            .unwrap();
    assert_eq!(dir, ("erased".to_owned(), None));
    assert_eq!(
        count(&p, "SELECT count(*) FROM directory.identifier").await,
        0
    );
    let crm: Option<String> = sqlx::query_scalar("SELECT full_name FROM crm.person")
        .fetch_one(p.t().test.admin())
        .await
        .unwrap();
    assert_eq!(crm.as_deref(), Some("Juno Park"));
    // A second run finds and erases nothing.
    assert!(h.find(&cx, &s).await.unwrap().is_empty());
    let again = h.erase(&cx, &s, EraseMode::Delete).await.unwrap();
    assert!(again.entries.is_empty(), "{again:?}");
}

#[tokio::test]
async fn directory_handler_works_while_disabled() {
    handler_works_in(PluginState::Disabled).await;
}

#[tokio::test]
async fn directory_handler_works_in_maintenance() {
    handler_works_in(PluginState::Maintenance).await;
}

#[tokio::test]
async fn directory_handler_works_while_the_purge_fence_is_set() {
    let p = PrivacyApi::new().await;
    juno(&p).await;
    sqlx::query("UPDATE directory.purge_fence SET purging_since = now()")
        .execute(p.t().test.admin())
        .await
        .unwrap();
    let h = handler(&p);
    let cx = system(&p);
    assert!(!h.find(&cx, &subject(EMAIL)).await.unwrap().is_empty());
    h.erase(&cx, &subject(EMAIL), EraseMode::Delete)
        .await
        .unwrap();
    let status: String = sqlx::query_scalar("SELECT status FROM directory.person")
        .fetch_one(p.t().test.admin())
        .await
        .unwrap();
    assert_eq!(status, "erased");
}

#[tokio::test]
async fn directory_handler_finds_nothing_when_purged() {
    let p = PrivacyApi::new().await;
    juno(&p).await;
    let admin: Ctx = session_cx(p.t(), MAYA, Role::Admin, 0);
    let plugins = &p.t().app.platform.plugins;
    // The dependents go first; each purge needs the plugin in maintenance.
    // Web Analytics and Product Analytics require the Directory since release R2.
    for dependent in [
        "campaigns",
        "crm",
        "meetings",
        "product-analytics",
        "revenue",
        "web-analytics",
    ] {
        force_state(&p, dependent, PluginState::Maintenance).await;
        plugins.purge(&admin, dependent, dependent).await.unwrap();
    }
    force_state(&p, "directory", PluginState::Maintenance).await;
    plugins
        .purge(&admin, "directory", "directory")
        .await
        .unwrap();
    assert_eq!(count(&p, "SELECT count(*) FROM directory.person").await, 0);

    let h = handler(&p);
    let cx = system(&p);
    let s = subject(EMAIL);
    assert!(h.find(&cx, &s).await.unwrap().is_empty());
    assert_eq!(h.export(&cx, &s).await.unwrap().row_count(), 0);
    let report = h.erase(&cx, &s, EraseMode::Delete).await.unwrap();
    assert!(report.entries.is_empty(), "{report:?}");
}
