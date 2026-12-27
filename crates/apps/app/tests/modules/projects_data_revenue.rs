//! Projects in Revenue (ADR-0112, PJ7 T5 and T6): sources scoped by project, every read filtered
//! by the caller's projects, changes decided against the source's project (a denied change leaves
//! the data unchanged), stamped events, the source-creation binding check, the guard on
//! `stripe_account` bindings, the backfill job and the readiness report, with isolation off and
//! on. The ClickHouse-backed figures (MRR, movements, cohorts, customers, catalog rows) need a
//! scratch ClickHouse and are not exercised here. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::{Value, json};
use support::integrations::{Api, borrowed, master_key};
use support::{MAYA, TOM, session_cx};
use uuid::Uuid;
use wrapt_core::principal::{DataClass, Role};
use wrapt_identity::GrantTarget;
use wrapt_integrations_stripe::fake::{FakeConfig, FakeStripe};
use wrapt_projects_api::DEFAULT_PROJECT_ID;
use wrapt_settings::GuardedWrite;

const MERGE: &str = "application/merge-patch+json";

async fn api(settings: &[(&str, &str)]) -> Api {
    let api = Api::new(settings).await;
    let admin = session_cx(&api.t, MAYA, Role::Admin, 60);
    for user in [MAYA, TOM] {
        api.t
            .app
            .platform
            .identity
            .grant_data_class(
                &admin,
                GrantTarget::User(user),
                DataClass::Revenue,
                "support",
                None,
            )
            .await
            .unwrap();
    }
    api
}

async fn get(api: &Api, who: &support::integrations::Session, uri: &str) -> (u16, Value) {
    let (status, _, body) = api.call(Some(who), "GET", uri, None).await;
    (status, body)
}

/// Switches isolation on and creates the second project `halcyon`.
async fn isolate(api: &Api) {
    let platform = &api.t.app.platform;
    let cx = wrapt_core::Ctx::system("test", platform.clock.clone());
    platform
        .settings
        .write_guarded(
            &cx,
            GuardedWrite::for_key("projects.isolation").unwrap(),
            json!(true),
        )
        .await
        .unwrap();
    platform.identity.evict_cached_all();
    let (status, _, body) = api
        .call(
            Some(&api.maya),
            "POST",
            "/api/v1/projects",
            Some(&json!({"slug": "halcyon", "name": "Halcyon"})),
        )
        .await;
    assert_eq!(status, 201, "{body}");
}

async fn halcyon(api: &Api) -> Uuid {
    sqlx::query_scalar("SELECT id FROM projects.project WHERE slug = 'halcyon'")
        .fetch_one(api.t.test.admin())
        .await
        .unwrap()
}

async fn source(api: &Api, key: &str, project: Option<Uuid>) -> Uuid {
    let id = Uuid::now_v7();
    if project.is_none() {
        // Pre-contract shape: a source the previous binary wrote has no project.
        sqlx::query("ALTER TABLE revenue.source ALTER COLUMN project_id DROP NOT NULL")
            .execute(api.t.test.admin())
            .await
            .unwrap();
    }
    sqlx::query(
        "INSERT INTO revenue.source (id, key, label, connection_id, stripe_account_id, api_version, currency, reporting_timezone, project_id)
         VALUES ($1, $2, $2, $3, $4, '2026-01-28', 'usd', 'UTC', $5)",
    )
    .bind(id)
    .bind(key)
    .bind(Uuid::now_v7())
    .bind(format!("acct_PJ7{key}"))
    .bind(project)
    .execute(api.t.test.admin())
    .await
    .unwrap();
    sqlx::query("INSERT INTO revenue.seat_setting (source_id, seat_metadata_key) VALUES ($1, 'product_name')")
        .bind(id)
        .execute(api.t.test.admin())
        .await
        .unwrap();
    sqlx::query("INSERT INTO revenue.exclusion (id, source_id, pattern) VALUES ($1, $2, $3)")
        .bind(Uuid::now_v7())
        .bind(id)
        .bind(format!("pattern-{key}"))
        .execute(api.t.test.admin())
        .await
        .unwrap();
    id
}

fn keys(list: &Value, field: &str) -> Vec<String> {
    let mut keys: Vec<String> = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i[field].as_str().unwrap().to_owned())
        .collect();
    keys.sort();
    keys
}

async fn patch_seat(api: &Api, source: &str, version: &str) -> (u16, Value) {
    let (status, body, _) = api
        .call_with(
            Some(&api.maya),
            "PATCH",
            &format!("/api/v1/revenue/seat-settings/{source}?project=halcyon"),
            Some(&json!({"unlimited_free_threshold": 77})),
            &[("content-type", MERGE), ("if-match", version)],
        )
        .await;
    (status, body)
}

#[tokio::test]
async fn with_isolation_off_nothing_shows_and_a_null_project_reads_as_the_first() {
    let api = api(&[]).await;
    source(&api, "legacy", None).await;
    let (status, list) = get(&api, &api.maya, "/api/v1/revenue/sources").await;
    assert_eq!(status, 200, "{list}");
    assert_eq!(keys(&list, "key"), ["legacy"]);
    assert!(list["items"][0].get("project").is_none(), "{list}");
    // A `project` parameter is ignored while isolation is off.
    let (status, list) = get(
        &api,
        &api.maya,
        "/api/v1/revenue/exclusions?project=nowhere",
    )
    .await;
    assert_eq!(status, 200, "{list}");
    assert_eq!(keys(&list, "source"), ["legacy"]);
    let (status, status_body) = get(&api, &api.tom, "/api/v1/revenue/status").await;
    assert_eq!(status, 200, "{status_body}");
    assert_eq!(status_body["sources"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn with_isolation_on_reads_keep_the_callers_projects_and_child_reads_are_404() {
    let api = api(&[]).await;
    source(&api, "alpha", Some(DEFAULT_PROJECT_ID)).await;
    isolate(&api).await;
    let h = halcyon(&api).await;
    source(&api, "beta", Some(h)).await;

    // The workspace admin reaches both projects; the status names them.
    let (status, all) = get(&api, &api.maya, "/api/v1/revenue/sources").await;
    assert_eq!(status, 200, "{all}");
    assert_eq!(keys(&all, "key"), ["alpha", "beta"]);
    let beta = all["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["key"] == "beta")
        .unwrap();
    assert_eq!(beta["project"]["slug"], "halcyon", "{all}");

    // A member of Default only sees Default's source, everywhere.
    let (status, st) = get(&api, &api.tom, "/api/v1/revenue/status").await;
    assert_eq!(status, 200, "{st}");
    assert_eq!(keys(&st["sources"].clone().into_items(), "key"), ["alpha"]);
    let (status, seats) = get(&api, &api.tom, "/api/v1/revenue/seat-settings/alpha").await;
    assert_eq!(status, 200, "{seats}");
    let (status, hidden) = get(&api, &api.tom, "/api/v1/revenue/seat-settings/beta").await;
    assert_eq!(
        status, 404,
        "another project's source is never confirmed: {hidden}"
    );
    // Lists are narrowed by `project`, and `all` widens to what the caller reaches.
    let (status, list) = get(&api, &api.tom, "/api/v1/revenue/exclusions?project=default").await;
    assert_eq!(status, 200, "{list}");
    assert_eq!(keys(&list, "source"), ["alpha"]);
    let (status, list) = get(&api, &api.tom, "/api/v1/revenue/exclusions?project=all").await;
    assert_eq!(status, 200, "{list}");
    assert_eq!(keys(&list, "source"), ["alpha"]);
    let (status, _) = get(&api, &api.tom, "/api/v1/revenue/exclusions?project=halcyon").await;
    assert_eq!(status, 404);
    let (status, list) = get(
        &api,
        &api.maya,
        "/api/v1/revenue/exclusions?project=halcyon",
    )
    .await;
    assert_eq!(status, 200, "{list}");
    assert_eq!(keys(&list, "source"), ["beta"]);
    let (status, list) = get(&api, &api.maya, "/api/v1/revenue/exclusions?project=all").await;
    assert_eq!(status, 200, "{list}");
    assert_eq!(keys(&list, "source"), ["alpha", "beta"]);
    // Two projects and none named: the admin must say which.
    let (status, body) = get(&api, &api.maya, "/api/v1/revenue/exclusions").await;
    assert_eq!(status, 422, "{body}");
    // The customer and figure reads of a hidden source answer 404 before ClickHouse is asked.
    let (status, _) = get(&api, &api.tom, "/api/v1/revenue/customers/beta/cus_1").await;
    assert_eq!(status, 404);
    let (status, _) = get(&api, &api.tom, "/api/v1/revenue/mrr?source=beta").await;
    assert_eq!(status, 404);
}

trait IntoItems {
    fn into_items(self) -> Value;
}

impl IntoItems for Value {
    fn into_items(self) -> Value {
        json!({ "items": self })
    }
}

#[tokio::test]
async fn a_change_in_an_archived_project_is_denied_and_changes_nothing() {
    let api = api(&[]).await;
    source(&api, "alpha", Some(DEFAULT_PROJECT_ID)).await;
    isolate(&api).await;
    let h = halcyon(&api).await;
    source(&api, "beta", Some(h)).await;
    // A change in a live project goes through, each against its own source's project.
    let (status, body) = patch_seat(&api, "beta", "\"1\"").await;
    assert_eq!(status, 200, "{body}");
    let archived = api
        .call(
            Some(&api.maya),
            "POST",
            "/api/v1/projects/halcyon:archive",
            None,
        )
        .await;
    assert_eq!(archived.0, 200, "{}", archived.2);
    let before: i64 = sqlx::query_scalar(
        "SELECT unlimited_free_threshold FROM revenue.seat_setting s JOIN revenue.source o ON o.id = s.source_id WHERE o.key = 'beta'",
    )
    .fetch_one(api.t.test.admin())
    .await
    .unwrap();
    let (status, body) = patch_seat(&api, "beta", "\"2\"").await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["code"], "project.archived", "{body}");
    for (method, uri, payload) in [
        ("POST", "/api/v1/revenue/sources/beta:pause", json!({})),
        (
            "POST",
            "/api/v1/revenue/exclusions",
            json!({"source": "beta", "pattern": "x"}),
        ),
        (
            "POST",
            "/api/v1/revenue/price-overrides",
            json!({"source": "beta", "price_id": "price_1"}),
        ),
    ] {
        let (status, _, body) = api.call(Some(&api.maya), method, uri, Some(&payload)).await;
        assert_eq!(status, 409, "{uri}: {body}");
    }
    let after: i64 = sqlx::query_scalar(
        "SELECT unlimited_free_threshold FROM revenue.seat_setting s JOIN revenue.source o ON o.id = s.source_id WHERE o.key = 'beta'",
    )
    .fetch_one(api.t.test.admin())
    .await
    .unwrap();
    assert_eq!(before, after);
    let rows: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM revenue.exclusion e JOIN revenue.source s ON s.id = e.source_id WHERE s.key = 'beta')
              + (SELECT count(*) FROM revenue.price_override)",
    )
    .fetch_one(api.t.test.admin())
    .await
    .unwrap();
    assert_eq!(rows, 1, "only the seeded exclusion exists");
    let status: String = sqlx::query_scalar("SELECT status FROM revenue.source WHERE key = 'beta'")
        .fetch_one(api.t.test.admin())
        .await
        .unwrap();
    assert_eq!(status, "active");
    // Default's source is still changeable.
    let (status, _, body) = api
        .call(
            Some(&api.maya),
            "POST",
            "/api/v1/revenue/price-overrides",
            Some(&json!({"source": "alpha", "price_id": "price_1"})),
        )
        .await;
    assert_eq!(status, 201, "{body}");
}

#[tokio::test]
async fn events_carry_the_owning_sources_project() {
    let api = api(&[]).await;
    source(&api, "alpha", Some(DEFAULT_PROJECT_ID)).await;
    isolate(&api).await;
    let h = halcyon(&api).await;
    source(&api, "beta", Some(h)).await;
    for (key, project) in [("alpha", "default"), ("beta", "halcyon")] {
        let (status, _, body) = api
            .call(
                Some(&api.maya),
                "POST",
                "/api/v1/revenue/price-overrides?project="
                    .to_owned()
                    .as_str(),
                Some(&json!({"source": key, "price_id": format!("price_{project}")})),
            )
            .await;
        assert_eq!(status, 201, "{key}: {body}");
    }
    let acl: Vec<(String, Value)> = sqlx::query_as(
        "SELECT payload->>'source_id', acl::jsonb FROM events.outbox WHERE type = 'revenue.override.created'",
    )
    .fetch_all(api.t.test.admin())
    .await
    .unwrap();
    assert_eq!(acl.len(), 2);
    for (source_id, acl) in acl {
        let key: String = sqlx::query_scalar("SELECT key FROM revenue.source WHERE id = $1")
            .bind(source_id.parse::<Uuid>().unwrap())
            .fetch_one(api.t.test.admin())
            .await
            .unwrap();
        let want = if key == "alpha" {
            DEFAULT_PROJECT_ID
        } else {
            h
        };
        assert_eq!(acl["project_id"], json!(want.to_string()), "{key}: {acl}");
    }
}

async fn not_ready(api: &Api) -> Vec<String> {
    let (status, _, body) = api
        .call(
            Some(&api.maya),
            "POST",
            "/api/v1/projects:activateIsolation",
            None,
        )
        .await;
    assert_eq!(status, 409, "{body}");
    body["not_ready"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["what"] == "revenue")
        .map(|n| n["reason"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn adoption_is_reported_after_the_backfill_job_only() {
    let api = api(&[]).await;
    source(&api, "legacy", None).await;
    let before = not_ready(&api).await;
    assert_eq!(
        before.len(),
        1,
        "revenue is not ready before the job: {before:?}"
    );
    let p = &api.t.app.platform;
    let deps = wrapt_app::revenue_deps(p);
    let cx = wrapt_core::Ctx::system("test", p.clock.clone());
    let report = wrapt_revenue::run_project_backfill(&deps, &cx)
        .await
        .unwrap();
    assert_eq!(report.sources, 1);
    let again = wrapt_revenue::run_project_backfill(&deps, &cx)
        .await
        .unwrap();
    assert_eq!(again.sources, 0);
    let project: Option<Uuid> = sqlx::query_scalar("SELECT project_id FROM revenue.source")
        .fetch_one(api.t.test.admin())
        .await
        .unwrap();
    assert_eq!(project, Some(DEFAULT_PROJECT_ID));
    let after = not_ready(&api).await;
    assert!(after.is_empty(), "adopted after the job: {after:?}");
}

const ACCOUNT: &str = "acct_DT7cToucan01";
const CONNECT: &str = "/api/v1/integrations/connections:connect";

#[tokio::test]
async fn a_source_needs_its_account_bound_to_the_project_and_the_binding_stays_while_it_exists() {
    let fake = FakeStripe::start(FakeConfig::default()).await;
    let settings = vec![
        (
            "WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY".to_owned(),
            master_key(),
        ),
        (
            "WRAPT__INTEGRATIONS__STRIPE__BASE_URL".to_owned(),
            fake.base_url(),
        ),
    ];
    let api = api(&borrowed(&settings)).await;
    let (status, _, connected) = api
        .call(
            Some(&api.maya),
            "POST",
            CONNECT,
            Some(&json!({
                "provider": "stripe", "scope_kind": "org",
                "config": {"source_key": "toucan", "label": "Toucan", "account_id": ACCOUNT},
                "secrets": {"api_key": fake.key(), "webhook_secret": "whsec_pj7_example"},
            })),
        )
        .await;
    assert_eq!(status, 200, "{connected}");
    let connection = connected["id"].as_str().unwrap().to_owned();
    isolate(&api).await;

    // Unbound: refused with the module's own code.
    let create = json!({"connection_id": connection, "project": "halcyon"});
    let (status, _, body) = api
        .call(
            Some(&api.maya),
            "POST",
            "/api/v1/revenue/sources",
            Some(&create),
        )
        .await;
    assert_eq!(status, 422, "{body}");
    assert_eq!(
        body["errors"][0]["code"], "revenue.account_not_bound",
        "{body}"
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM revenue.source")
        .fetch_one(api.t.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 0);

    // Bound to halcyon: the source is created there; bound elsewhere it would be refused.
    let (status, _, binding) = api
        .call(
            Some(&api.maya),
            "POST",
            "/api/v1/projects/halcyon/resources",
            Some(&json!({"kind": "stripe_account", "external_id": ACCOUNT})),
        )
        .await;
    assert_eq!(status, 201, "{binding}");
    let (status, _, body) = api
        .call(
            Some(&api.maya),
            "POST",
            "/api/v1/revenue/sources",
            Some(&json!({"connection_id": connection, "project": "default"})),
        )
        .await;
    assert_eq!(status, 422, "bound to halcyon, not to default: {body}");
    let (status, _, body) = api
        .call(
            Some(&api.maya),
            "POST",
            "/api/v1/revenue/sources",
            Some(&create),
        )
        .await;
    assert_eq!(status, 201, "{body}");
    assert_eq!(body["project"]["slug"], "halcyon", "{body}");
    assert_eq!(
        sqlx::query_scalar::<_, Option<Uuid>>("SELECT project_id FROM revenue.source")
            .fetch_one(api.t.test.admin())
            .await
            .unwrap(),
        Some(halcyon(&api).await)
    );

    // The binding stays while the source exists.
    let id = binding["id"].as_str().unwrap();
    let (status, _, body) = api
        .call(
            Some(&api.maya),
            "DELETE",
            &format!("/api/v1/projects/halcyon/resources/{id}"),
            None,
        )
        .await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["module_code"], "project.resource_in_use", "{body}");
}

/// The reason of a problem body.
fn code(body: &Value) -> String {
    body["reason"].as_str().unwrap_or_default().to_owned()
}

#[tokio::test]
async fn the_catalog_resolves_the_only_source_per_project_and_reports_ambiguity_and_none_per_project()
 {
    // No ClickHouse behind this app: a read that resolves its source reaches the store and is
    // `503`; the source errors (`409`) come before the store, so the resolution is what shows.
    let api = api(&[]).await;
    source(&api, "alpha", Some(DEFAULT_PROJECT_ID)).await;
    isolate(&api).await;
    let h = halcyon(&api).await;
    source(&api, "beta", Some(h)).await;
    let prices = |q: &str| format!("/api/v1/revenue/catalog/prices{q}");

    // Each project has exactly one source: the fallback picks it (the store is then asked).
    for project in ["default", "halcyon"] {
        let (status, body) = get(&api, &api.maya, &prices(&format!("?project={project}"))).await;
        assert_eq!(status, 503, "{project}: {body}");
    }
    // The state names each project's own source and says that this server has no store.
    for (project, key) in [("default", "alpha"), ("halcyon", "beta")] {
        let path = format!("/api/v1/revenue/catalog?project={project}");
        let (status, body) = get(&api, &api.maya, &path).await;
        assert_eq!(status, 200, "{project}: {body}");
        assert_eq!(body["available"], false);
        assert_eq!(body["sources"].as_array().unwrap().len(), 1, "{body}");
        assert_eq!(body["sources"][0]["key"], key);
    }
    // Across both projects (no project named, an admin reaches both) the source is ambiguous.
    let (status, body) = get(&api, &api.maya, &prices("?project=all")).await;
    assert_eq!(
        (status, code(&body).as_str()),
        (409, "source_ambiguous"),
        "{body}"
    );
    // A named source of the other project is not found in this one.
    let (status, _) = get(&api, &api.maya, &prices("?project=default&source=beta")).await;
    assert_eq!(status, 404);
    // A second source in halcyon makes only halcyon ambiguous.
    source(&api, "gamma", Some(h)).await;
    let (status, body) = get(&api, &api.maya, &prices("?project=halcyon")).await;
    assert_eq!(
        (status, code(&body).as_str()),
        (409, "source_ambiguous"),
        "{body}"
    );
    let (status, body) = get(&api, &api.maya, &prices("?project=default")).await;
    assert_eq!(status, 503, "{body}");
    // A project without a source: `no_source`, not the other project's source.
    sqlx::query("UPDATE revenue.source SET project_id = $1 WHERE key = 'alpha'")
        .bind(h)
        .execute(api.t.test.admin())
        .await
        .unwrap();
    let (status, body) = get(&api, &api.maya, &prices("?project=default")).await;
    assert_eq!((status, code(&body).as_str()), (409, "no_source"), "{body}");
}

/// A fake-Stripe app with one connected, not yet sourced, connection.
async fn connected() -> (Api, String, FakeStripe) {
    let fake = FakeStripe::start(FakeConfig::default()).await;
    let settings = vec![
        (
            "WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY".to_owned(),
            master_key(),
        ),
        (
            "WRAPT__INTEGRATIONS__STRIPE__BASE_URL".to_owned(),
            fake.base_url(),
        ),
    ];
    let api = api(&borrowed(&settings)).await;
    let (status, _, connected) = api
        .call(
            Some(&api.maya),
            "POST",
            CONNECT,
            Some(&json!({
                "provider": "stripe", "scope_kind": "org",
                "config": {"source_key": "toucan", "label": "Toucan", "account_id": ACCOUNT},
                "secrets": {"api_key": fake.key(), "webhook_secret": "whsec_pj7_example"},
            })),
        )
        .await;
    assert_eq!(status, 200, "{connected}");
    let connection = connected["id"].as_str().unwrap().to_owned();
    (api, connection, fake)
}

async fn drain(api: &Api) {
    wrapt_testkit::events::drain(&api.t.app.platform.events, api.t.test.db())
        .await
        .unwrap();
}

async fn source_projects(api: &Api) -> Vec<Option<Uuid>> {
    sqlx::query_scalar("SELECT project_id FROM revenue.source")
        .fetch_all(api.t.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn the_connection_event_makes_no_source_for_an_unbound_account_under_isolation_so_it_can_be_bound_then_connected()
 {
    let (api, connection, _fake) = connected().await;
    isolate(&api).await;
    // The connection event arrives with isolation on and the account bound nowhere: no source is
    // made (it would take the first project and the binding guard would then refuse binding the
    // account to another one).
    drain(&api).await;
    assert!(source_projects(&api).await.is_empty());
    // The admin binds the account to halcyon, then connects the source there explicitly.
    let (status, _, binding) = api
        .call(
            Some(&api.maya),
            "POST",
            "/api/v1/projects/halcyon/resources",
            Some(&json!({"kind": "stripe_account", "external_id": ACCOUNT})),
        )
        .await;
    assert_eq!(status, 201, "{binding}");
    let (status, _, body) = api
        .call(
            Some(&api.maya),
            "POST",
            "/api/v1/revenue/sources",
            Some(&json!({"connection_id": connection, "project": "halcyon"})),
        )
        .await;
    assert_eq!(status, 201, "{body}");
    assert_eq!(body["project"]["slug"], "halcyon", "{body}");
    assert_eq!(source_projects(&api).await, [Some(halcyon(&api).await)]);
}

#[tokio::test]
async fn the_connection_event_uses_the_binding_under_isolation_and_the_first_project_with_isolation_off()
 {
    // Isolation off: the source is made in the first project, as before.
    let (api, _connection, _fake) = connected().await;
    drain(&api).await;
    assert_eq!(source_projects(&api).await, [Some(DEFAULT_PROJECT_ID)]);

    // Isolation on with a binding: the bound project.
    let (api, _connection, _fake) = connected().await;
    isolate(&api).await;
    let (status, _, binding) = api
        .call(
            Some(&api.maya),
            "POST",
            "/api/v1/projects/halcyon/resources",
            Some(&json!({"kind": "stripe_account", "external_id": ACCOUNT})),
        )
        .await;
    assert_eq!(status, 201, "{binding}");
    drain(&api).await;
    assert_eq!(source_projects(&api).await, [Some(halcyon(&api).await)]);
}

#[tokio::test]
async fn the_status_and_the_source_list_are_scoped_to_the_selected_project() {
    let api = api(&[]).await;
    let alpha = source(&api, "alpha", Some(DEFAULT_PROJECT_ID)).await;
    isolate(&api).await;
    let h = halcyon(&api).await;
    let beta = source(&api, "beta", Some(h)).await;
    // Differently denominated: a screen that took the first source of the other project would
    // ask for reports of a currency that source does not have.
    for (id, currency) in [(alpha, "usd"), (beta, "eur")] {
        sqlx::query("UPDATE revenue.source SET currency = $2 WHERE id = $1")
            .bind(id)
            .bind(currency)
            .execute(api.t.test.admin())
            .await
            .unwrap();
    }
    for (project, expected) in [
        ("default", vec!["alpha"]),
        ("halcyon", vec!["beta"]),
        ("all", vec!["alpha", "beta"]),
    ] {
        let (status, list) = get(
            &api,
            &api.maya,
            &format!("/api/v1/revenue/sources?project={project}"),
        )
        .await;
        assert_eq!(status, 200, "{list}");
        assert_eq!(keys(&list, "key"), expected, "sources, project={project}");
        let (status, state) = get(
            &api,
            &api.maya,
            &format!("/api/v1/revenue/status?project={project}"),
        )
        .await;
        assert_eq!(status, 200, "{state}");
        let mut seen: Vec<&str> = state["sources"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["key"].as_str().unwrap())
            .collect();
        seen.sort_unstable();
        assert_eq!(seen, expected, "status, project={project}");
    }
    // A project that does not exist is the caller's error, not an empty list.
    let (status, _) = get(&api, &api.maya, "/api/v1/revenue/sources?project=nowhere").await;
    assert_eq!(status, 404);
}
