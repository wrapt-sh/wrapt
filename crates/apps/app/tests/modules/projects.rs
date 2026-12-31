//! The projects registry in the composed app (PJ1a T6): bootstrap, the `/projects` routes, the
//! rollout gate with no adopting module, the first-project start-up passes and the identity
//! provider, with isolation off and on. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::{Value, json};
use support::settings::{BOOTSTRAP, SettingsApi};
use wrapt_projects_api::DEFAULT_PROJECT_ID;
use wrapt_settings::GuardedWrite;

const PROJECTS: &str = "/api/v1/projects";
const ACTIVATE: &str = "/api/v1/projects:activateIsolation";

async fn force_isolation(api: &SettingsApi) {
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
}

fn module_ids(project: &Value) -> Vec<String> {
    project["modules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn bootstrap_lists_default_for_everyone_while_isolation_is_off() {
    let api = SettingsApi::new().await;
    for browser in [&api.maya, &api.tom] {
        let (body, _) = api
            .check(browser.request("GET", BOOTSTRAP, None), 200)
            .await;
        assert_eq!(body["isolation"], false);
        let projects = body["projects"].as_array().unwrap();
        assert_eq!(projects.len(), 1, "{body}");
        assert_eq!(projects[0]["id"], DEFAULT_PROJECT_ID.to_string());
        assert_eq!(projects[0]["slug"], "default");
        assert_eq!(projects[0]["name"], "Default");
        // Every switchable module is on.
        let modules = module_ids(&projects[0]);
        assert_eq!(modules, wrapt_app::SWITCHABLE);
        assert!(
            projects[0]["modules"]
                .as_array()
                .unwrap()
                .iter()
                .all(|m| m["enabled"] == true)
        );
    }
    // The workspace admin is a project admin of Default; Tom a member.
    let (maya, _) = api
        .check(api.maya.request("GET", BOOTSTRAP, None), 200)
        .await;
    let (tom, _) = api
        .check(api.tom.request("GET", BOOTSTRAP, None), 200)
        .await;
    assert_eq!(maya["projects"][0]["role"], "admin");
    assert_eq!(tom["projects"][0]["role"], "member");
}

#[tokio::test]
async fn bootstrap_says_how_the_setup_of_a_module_ended() {
    let api = SettingsApi::new().await;
    let loops = |body: &Value| {
        body["projects"][0]["modules"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["id"] == "loops")
            .unwrap()
            .clone()
    };
    let (before, _) = api
        .check(api.maya.request("GET", BOOTSTRAP, None), 200)
        .await;
    assert!(loops(&before).get("setup").is_none(), "{before}");
    let path = "/api/v1/projects/default/modules/loops:finishSetup";
    let template = "/api/v1/projects/{slug}/modules/{module}:finishSetup";
    let body = json!({"outcome": "done"});
    for (browser, status) in [(&api.tom, 403), (&api.maya, 200)] {
        let request = browser.request("POST", path, Some(body.clone()));
        support::admin::check(&api, request, template, status).await;
    }
    for browser in [&api.maya, &api.tom] {
        let (after, _) = api
            .check(browser.request("GET", BOOTSTRAP, None), 200)
            .await;
        assert_eq!(loops(&after)["setup"], "done");
        assert_eq!(loops(&after)["enabled"], true);
    }
}

#[tokio::test]
async fn bootstrap_with_isolation_on_shows_the_callers_projects_and_the_flag() {
    let api = SettingsApi::new().await;
    force_isolation(&api).await;
    // A second project exists; Tom is not in it, Maya sees it as a workspace admin.
    let (created, _) = api
        .check(
            api.maya.request(
                "POST",
                PROJECTS,
                Some(json!({"slug": "halcyon", "name": "Halcyon"})),
            ),
            201,
        )
        .await;
    assert_eq!(created["slug"], "halcyon");
    let (maya, _) = api
        .check(api.maya.request("GET", BOOTSTRAP, None), 200)
        .await;
    assert_eq!(maya["isolation"], true);
    let mut slugs: Vec<&str> = maya["projects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["slug"].as_str().unwrap())
        .collect();
    slugs.sort_unstable();
    assert_eq!(slugs, ["default", "halcyon"]);
    assert!(
        maya["projects"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["role"] == "admin")
    );
    let (tom, _) = api
        .check(api.tom.request("GET", BOOTSTRAP, None), 200)
        .await;
    assert_eq!(tom["isolation"], true);
    let slugs: Vec<&str> = tom["projects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["slug"].as_str().unwrap())
        .collect();
    assert_eq!(
        slugs,
        ["default"],
        "a member sees only the projects of theirs"
    );
    // The other bootstrap fields are the same as with isolation off.
    assert_eq!(maya["modules"], tom["modules"]);
}

#[tokio::test]
async fn the_projects_routes_work_in_the_composed_app() {
    let api = SettingsApi::new().await;
    let (list, _) = api.check(api.tom.request("GET", PROJECTS, None), 200).await;
    assert_eq!(list["items"][0]["project"]["slug"], "default");
    api.problem(
        api.tom
            .request("GET", &format!("{PROJECTS}?scope=all"), None),
        403,
        "forbidden",
    )
    .await;
    // Isolation is off: a second project is refused.
    api.problem(
        api.maya.request(
            "POST",
            PROJECTS,
            Some(json!({"slug": "halcyon", "name": "Halcyon"})),
        ),
        409,
        "projects.isolation_off",
    )
    .await;
}

#[tokio::test]
async fn activation_lists_every_switchable_module_as_not_ready() {
    let api = SettingsApi::new().await;
    let body = api
        .problem(api.maya.request("POST", ACTIVATE, None), 409, "conflict")
        .await;
    assert_eq!(body["module_code"], "projects.isolation_not_ready");
    let items = body["not_ready"].as_array().unwrap();
    // The modules that adopted projects report. Web, Product, A/B and Revenue (PJ7), Loops and
    // Boards (PJ5), Notes (PJ3) and Campaigns (PJ6) have no row waiting in a fresh database, so they
    // are ready and not listed. The CRM (PJ6) waits for its backfill (seeded pipeline, rules and
    // fields). Tasks (PJ3), Meetings (PJ4) and Threads (PJ5, its migrate job has not run in a fresh
    // app) report; Threads is not adopted (Tasks, with its columns NOT NULL since PJ8a, and
    // Meetings, since FU1 its tasks seam is wired, are ready on a fresh database); every other switchable module still does not report.
    let reporting = ["web", "product", "ab", "revenue", "loops", "boards"];
    for module in wrapt_app::SWITCHABLE
        .iter()
        .filter(|m| !reporting.contains(m) && !["crm", "campaigns"].contains(m))
    {
        if ["notes", "meetings", "tasks"].contains(module) {
            assert!(
                !items.iter().any(|n| n["what"] == *module),
                "{module} is ready on a fresh database: {body}"
            );
            continue;
        }
        let reason = if *module == "threads" {
            "not_adopted"
        } else {
            "not_reported"
        };
        assert!(
            items
                .iter()
                .any(|n| n["what"] == *module && n["reason"] == reason),
            "{module} must be listed as {reason}: {body}"
        );
    }
    // The CRM seeds its pipeline, rules and fields with their project since PJ8a, so it has no
    // row waiting either.
    assert!(!items.iter().any(|n| n["what"] == "crm"), "{body}");
    assert!(!items.iter().any(|n| n["what"] == "campaigns"), "{body}");
    // The platform tables are done in a fresh database (no proposal, entity, document, activity row
    // or item is waiting for a project).
    assert!(!items.iter().any(|n| n["what"] == "graph.entity"), "{body}");
    assert_eq!(
        items.len(),
        // Not listed: `reporting`, Notes, Meetings, Tasks, the CRM and Campaigns (`shell.proposal` no
        // longer is); listed: Threads and Mail.
        wrapt_app::SWITCHABLE
            .iter()
            .filter(|m| !reporting.contains(m)
                && !["notes", "meetings", "tasks", "crm", "campaigns"].contains(m))
            .count(),
        "nothing else is listed: {body}"
    );
    for table in [
        "graph.entity",
        "search.document",
        "events.activity",
        "identity.agent_grant",
        "shell.inbox_item",
        "shell.proposal",
    ] {
        assert!(!items.iter().any(|n| n["what"] == table), "{table}: {body}");
    }
    // Members are refused before anything is checked.
    api.problem(api.tom.request("POST", ACTIVATE, None), 403, "forbidden")
        .await;
    assert!(!api.t.app.platform.projects.isolation_on());
}

#[tokio::test]
async fn the_generic_settings_api_cannot_activate_isolation() {
    let api = SettingsApi::new().await;
    api.problem(
        api.maya.request(
            "PATCH",
            "/api/v1/admin/settings/projects.isolation",
            Some(json!({"value": true})),
        ),
        409,
        "projects.isolation_guarded",
    )
    .await;
    assert!(!api.t.app.platform.projects.isolation_on());
}

#[tokio::test]
async fn startup_checks_initialize_the_first_project_once() {
    let api = SettingsApi::new().await;
    let t = &api.t;
    // A deployed database: jobs synced; the registry itself holds no `jobs` grants.
    let cx = wrapt_core::Ctx::system("test", t.clock.clone());
    t.app
        .jobs
        .sync(t.test.db(), &cx, wrapt_jobs::Generation(1))
        .await
        .unwrap();
    t.app.startup_checks(None).await.unwrap();
    // Again: idempotent.
    t.app.startup_checks(None).await.unwrap();
    let members: i64 =
        sqlx::query_scalar("SELECT count(*) FROM projects.member WHERE project_id = $1")
            .bind(DEFAULT_PROJECT_ID)
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    assert_eq!(members, 2, "Maya and Tom");
    let admins: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM projects.member WHERE project_id = $1 AND role = 'admin'",
    )
    .bind(DEFAULT_PROJECT_ID)
    .fetch_one(t.test.admin())
    .await
    .unwrap();
    assert_eq!(admins, 1, "the workspace admin is a project admin");
    let (currency, initialized): (String, bool) =
        sqlx::query_as("SELECT currency, currency_initialized FROM projects.project WHERE id = $1")
            .bind(DEFAULT_PROJECT_ID)
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    assert_eq!((currency.as_str(), initialized), ("USD", true));
}

/// One company with one open deal that stores a monthly amount, by SQL, in the seeded pipeline.
async fn store_a_priced_deal(t: &support::TestApp) {
    sqlx::query(
        "INSERT INTO crm.company (id, number, name, origin, created_by, updated_by, created_via, \
         updated_via, project_id) SELECT gen_random_uuid(), 9001, 'Kestrel Robotics', 'manual', \
         '00000000-0000-7000-8000-000000000001'::uuid, '00000000-0000-7000-8000-000000000001'::uuid, \
         '{}', '{}', (SELECT project_id FROM crm.pipeline LIMIT 1)",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO crm.deal (id, number, company_id, pipeline_id, stage_id, rank, \
         stage_entered_at, value_cents, created_by, updated_by, created_via, updated_via) \
         SELECT gen_random_uuid(), 9001, c.id, p.id, \
                (SELECT s.id FROM crm.stage s WHERE s.pipeline_id = p.id ORDER BY s.position LIMIT 1), \
                'a0', now(), 12000, \
                '00000000-0000-7000-8000-000000000001'::uuid, \
                '00000000-0000-7000-8000-000000000001'::uuid, '{}', '{}' \
         FROM crm.company c, crm.pipeline p WHERE c.number = 9001 LIMIT 1",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
}

async fn first_project_flags(t: &support::TestApp) -> (String, bool) {
    sqlx::query_as("SELECT currency, currency_initialized FROM projects.project WHERE id = $1")
        .bind(DEFAULT_PROJECT_ID)
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

/// CP3b: the CRM keeps no currency, so stored deal amounts before the first project's currency
/// was initialized stop start-up (they cannot be proven to be in the currency it would get). The
/// error names the operator's recovery, which works on the migrated schema (the pipeline's
/// column is already dropped).
#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn startup_stops_when_the_crm_holds_amounts_before_the_currency_is_initialized() {
    let api = SettingsApi::new().await;
    let t = &api.t;
    let cx = wrapt_core::Ctx::system("test", t.clock.clone());
    t.app
        .jobs
        .sync(t.test.db(), &cx, wrapt_jobs::Generation(1))
        .await
        .unwrap();
    store_a_priced_deal(t).await;
    api.check(
        api.maya.request(
            "PATCH",
            "/api/v1/admin/settings/campaigns.currency",
            Some(json!({"value": "EUR"})),
        ),
        200,
    )
    .await;
    let error = t.app.startup_checks(None).await.unwrap_err();
    assert!(
        error.problems.iter().any(|p| matches!(p, wrapt_app::StartupProblem::Projects(m) if m.contains("deal amounts") && m.contains("currency_initialized"))),
        "{error:?}"
    );
    // Nothing was persisted: the first project keeps its currency and the flag stays false.
    assert_eq!(first_project_flags(t).await, ("USD".to_owned(), false));
    // The operator confirms the currency of the amounts with the statement the error names; the
    // next start-up goes through and leaves it alone.
    sqlx::query(
        "UPDATE projects.project SET currency = 'USD', currency_initialized = true \
         WHERE slug = 'default'",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
    t.app.startup_checks(None).await.unwrap();
    assert_eq!(first_project_flags(t).await, ("USD".to_owned(), true));
}

/// With no stored CRM amount the first project takes Campaigns' stored currency, as before.
#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn an_empty_crm_lets_the_first_project_take_the_campaigns_currency() {
    let api = SettingsApi::new().await;
    let t = &api.t;
    persisted_eur_campaigns(t).await;
    t.app.startup_checks(None).await.unwrap();
    assert_eq!(first_project_flags(t).await, ("EUR".to_owned(), true));
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn a_cold_start_reads_the_persisted_currency_before_initializing_the_first_project() {
    let api = SettingsApi::new().await;
    let t = &api.t;
    let cx = wrapt_core::Ctx::system("test", t.clock.clone());
    t.app
        .jobs
        .sync(t.test.db(), &cx, wrapt_jobs::Generation(1))
        .await
        .unwrap();
    // The stored state a restarted process finds: Campaigns persisted EUR and the pipelines are
    // EUR, but this process has not loaded settings yet (its snapshot still has the defaults).
    sqlx::query(
        "INSERT INTO settings.value (key, value, version, updated_at) \
         VALUES ('campaigns.currency', '\"EUR\"'::jsonb, 1, now())",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
    t.app.startup_checks(None).await.unwrap();
    let (currency, initialized): (String, bool) =
        sqlx::query_as("SELECT currency, currency_initialized FROM projects.project WHERE id = $1")
            .bind(DEFAULT_PROJECT_ID)
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    assert_eq!((currency.as_str(), initialized), ("EUR", true));
}

async fn persisted_eur_campaigns(t: &support::TestApp) {
    let cx = wrapt_core::Ctx::system("test", t.clock.clone());
    t.app
        .jobs
        .sync(t.test.db(), &cx, wrapt_jobs::Generation(1))
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO settings.value (key, value, version, updated_at) \
         VALUES ('campaigns.currency', '\"EUR\"'::jsonb, 1, now())",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn a_disabled_crm_still_has_its_amounts_checked() {
    let api = SettingsApi::new().await;
    let t = &api.t;
    persisted_eur_campaigns(t).await;
    store_a_priced_deal(t).await;
    sqlx::query(
        "INSERT INTO settings.value (key, value, version, updated_at) \
         VALUES ('crm.enabled', '{\"all\": false}'::jsonb, 1, now())",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
    let error = t.app.startup_checks(None).await.unwrap_err();
    assert!(
        error.problems.iter().any(
            |p| matches!(p, wrapt_app::StartupProblem::Projects(m) if m.contains("deal amounts"))
        ),
        "{error}"
    );
}

struct Adopter {
    module: &'static str,
    unscoped: i64,
}

#[async_trait::async_trait]
impl wrapt_projects_api::ModuleAdoption for Adopter {
    fn module(&self) -> &str {
        self.module
    }
    async fn project_adopted(&self) -> Result<bool, String> {
        Ok(true)
    }
    async fn count_unscoped(&self) -> Result<i64, String> {
        Ok(self.unscoped)
    }
}

#[tokio::test]
async fn adopters_registered_with_the_builder_reach_the_gate() {
    use wrapt_app::{AppBuilder, SWITCHABLE};
    let adapter: wrapt_app::Registration = Box::new(|app: &mut AppBuilder| {
        for module in SWITCHABLE {
            let unscoped = i64::from(*module == "loops") * 3;
            app.project_adoption(std::sync::Arc::new(Adopter { module, unscoped }));
        }
    });
    let t = support::app_with(vec![adapter]).await;
    support::load_fixture_people(&t).await;
    let app = support::http_app(&t);
    let spec = support::spec::Spec::new(&wrapt_app::http::document(&t.app).unwrap());
    let maya = support::settings::Browser::login(&t, &app, support::MAYA).await;
    let tom = support::settings::Browser::login(&t, &app, support::TOM).await;
    let api = SettingsApi {
        t,
        app,
        spec,
        maya,
        tom,
    };
    let body = api
        .problem(api.maya.request("POST", ACTIVATE, None), 409, "conflict")
        .await;
    let items = body["not_ready"].as_array().unwrap();
    // Every module reported and the platform tables are done; only Loops still has unscoped rows.
    assert!(
        items
            .iter()
            .any(|n| n["what"] == "loops" && n["reason"] == "unscoped_rows"),
        "{body}"
    );
    assert!(
        !items.iter().any(|n| n["what"] == "threads"),
        "an adopted module is not listed: {body}"
    );
    assert_eq!(items.len(), 1, "{body}");
}

const SEARCH_ROW: &str = "INSERT INTO search.document (doc_id, entity_id, ref, module, kind, \
     part, anchor, title, subtitle, body, keywords, keyword_text, facets, lang, visibility, \
     acl_principals, data_classes, affinity, occurred_at, updated_at, source_version, doc_sha256) \
     VALUES ($1, $2, 'TH-900', 'threads', 'thread', 'main', NULL, 'Fictional thread', NULL, '', \
     '{}', '', '{}'::jsonb, 'search.simple'::text::regconfig, 'org', '{}', '{}', '{}', NULL, \
     now(), 1, '\\x00')";
const ACTIVITY_ROW: &str = "INSERT INTO events.activity (id, event_id, occurred_at, subject_id, \
     subject_ref, related_ids, actor, actor_user_id, kind, data, summary, notable, coalesce_key, \
     visibility, acl_principals, data_class, data_classes) \
     VALUES ($1, $2, now(), $3, 'TH-900', $4, '{}'::jsonb, $5, 'threads.thread.created', \
     '{}'::jsonb, 'Created', false, NULL, 'org', $6, NULL, $7)";
/// A legacy proposal: a create with no project (the column did not exist when it was made).
const PROPOSAL_ROW: &str = "INSERT INTO shell.proposal (id, number, kind, class, target_ref, \
     target_id, target_module, base_version, payload, rationale_md, sources, confidence, \
     source_ref, source_id, proposer, created_by, submitted, idempotency_key, state, reviewers, \
     expires_at, visibility, acl_principals, data_class, created_at, updated_at, fields, \
     field_classes, policy_outcome, guards, test) \
     VALUES ($1, 9001, 'crm.field', 'entity_create', NULL, NULL, 'crm', NULL, '{}', NULL, '[]', \
     NULL, 'user', NULL, '{}', $2, '{}', 'legacy', 'pending', '{}', now() + interval '1 day', \
     'org', '{}', NULL, now(), now(), '{}', '{}', NULL, NULL, false)";
const INBOX_ROW: &str = "INSERT INTO shell.inbox_item (id, recipient_id, type_id, class, \
     severity, subject_ref, subject_id, source_ref, source_event_id, actor, title, body_md, \
     group_key, dedupe_key, primary_action, lifecycle, state, due_at, overflow, created_at, \
     updated_at) VALUES ($1, $2, 'tasks.assigned', 'assignment', 'info', 'TH-900', $3, NULL, \
     NULL, '{}'::jsonb, 'Legacy', '', NULL, NULL, 'open', 'event', 'open', NULL, false, now(), \
     now())";

async fn not_done(api: &SettingsApi) -> Vec<String> {
    let body = api
        .problem(api.maya.request("POST", ACTIVATE, None), 409, "conflict")
        .await;
    body["not_ready"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["reason"] == "not_done")
        .map(|n| n["what"].as_str().unwrap().to_owned())
        .collect()
}

/// A thread entity whose graph row has `project` (a null one is a module not yet migrated).
async fn entity(api: &SettingsApi, number: i32, project: Option<uuid::Uuid>) -> uuid::Uuid {
    let id = uuid::Uuid::now_v7();
    sqlx::query(
        "INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, visibility, \
         project_id) VALUES ($1, 'TH', $2, 'threads', 'thread', 'Fictional thread', 'org', $3)",
    )
    .bind(id)
    .bind(number)
    .bind(project)
    .execute(api.t.test.admin())
    .await
    .unwrap();
    id
}

#[tokio::test]
async fn activation_is_refused_while_legacy_rows_wait_for_a_project_and_for_a_stale_search_copy() {
    let api = SettingsApi::new().await;
    let platform = &api.t.app.platform;
    let cx = wrapt_core::Ctx::system("test", platform.clock.clone());
    platform
        .graph
        .sync_registry(&platform.db, &cx)
        .await
        .unwrap();
    assert_eq!(not_done(&api).await, Vec::<String>::new());
    let admin = api.t.test.admin();
    let user: uuid::Uuid = sqlx::query_scalar("SELECT id FROM identity.\"user\" LIMIT 1")
        .fetch_one(admin)
        .await
        .unwrap();

    // Legacy rows about an entity whose project is known: nothing copied them yet.
    let migrated = entity(&api, 900, Some(DEFAULT_PROJECT_ID)).await;
    sqlx::query(SEARCH_ROW)
        .bind(uuid::Uuid::now_v7())
        .bind(migrated)
        .execute(admin)
        .await
        .unwrap();
    sqlx::query(ACTIVITY_ROW)
        .bind(uuid::Uuid::now_v7())
        .bind(uuid::Uuid::now_v7())
        .bind(migrated)
        .bind(Vec::<uuid::Uuid>::new())
        .bind(user)
        .bind(Vec::<uuid::Uuid>::new())
        .bind(Vec::<String>::new())
        .execute(admin)
        .await
        .unwrap();
    sqlx::query(INBOX_ROW)
        .bind(uuid::Uuid::now_v7())
        .bind(user)
        .bind(migrated)
        .execute(admin)
        .await
        .unwrap();
    sqlx::query(PROPOSAL_ROW)
        .bind(uuid::Uuid::now_v7())
        .bind(user)
        .execute(admin)
        .await
        .unwrap();
    let listed = not_done(&api).await;
    for table in [
        "search.document",
        "events.activity",
        "shell.inbox_item",
        "shell.proposal",
    ] {
        assert!(listed.iter().any(|t| t == table), "{table} in {listed:?}");
    }

    // The sync jobs run: all three are done.
    wrapt_search::ProjectSync::new(platform.db.clone(), platform.graph.clone())
        .sync(&cx, None, &tokio_util::sync::CancellationToken::new())
        .await
        .unwrap();
    wrapt_shell::InboxProjectBackfill::new(platform.db.clone(), platform.graph.clone())
        .backfill(&cx, None, || false)
        .await
        .unwrap();
    let projects_of = |db: wrapt_db::Db,
                       graph: wrapt_graph::Graph|
     -> wrapt_events::project_backfill::ProjectLookup {
        std::sync::Arc::new(move |cx, ids| {
            let (db, graph) = (db.clone(), graph.clone());
            Box::pin(async move {
                let mut tx = wrapt_db::Tx::begin(&db, wrapt_graph::SCHEMA, cx)
                    .await
                    .map_err(|e| e.to_string())?;
                let out = graph.projects_of(&mut tx, ids).await;
                let _ = tx.rollback().await;
                out.map_err(|e| e.to_string())
            })
        })
    };
    wrapt_events::project_backfill::ActivityProjectBackfill::new(
        platform.db.clone(),
        projects_of(platform.db.clone(), platform.graph.clone()),
    )
    .backfill(&cx, None, || false)
    .await
    .unwrap();
    assert_eq!(not_done(&api).await, vec!["shell.proposal".to_owned()]);
    wrapt_shell::ProposalProjectBackfill::new(platform.db.clone(), platform.graph.clone())
        .backfill(&cx, || false)
        .await
        .unwrap();
    assert_eq!(not_done(&api).await, Vec::<String>::new());

    // Search copied before the graph migration: the document was indexed while the module's graph
    // rows had no project (null equals null), then the module's backfill set the graph project.
    let late = entity(&api, 901, None).await;
    sqlx::query(SEARCH_ROW)
        .bind(uuid::Uuid::now_v7())
        .bind(late)
        .execute(admin)
        .await
        .unwrap();
    assert!(
        !not_done(&api).await.iter().any(|t| t == "search.document"),
        "null equals null: nothing to flag yet"
    );
    sqlx::query("UPDATE graph.entity SET project_id = $2 WHERE id = $1")
        .bind(late)
        .bind(DEFAULT_PROJECT_ID)
        .execute(admin)
        .await
        .unwrap();
    let listed = not_done(&api).await;
    assert!(listed.iter().any(|t| t == "search.document"), "{listed:?}");
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn change_currency_is_guarded_by_crm_and_campaigns() {
    let api = SettingsApi::new().await;
    let change = |body: Value| {
        api.maya.request(
            "POST",
            &format!("{PROJECTS}/default:changeCurrency"),
            Some(body),
        )
    };
    let answer = |request| async {
        let response = support::send(&api.app, request, None).await;
        let status = response.status().as_u16();
        (status, support::body_json(response).await)
    };
    // A campaign with a budget in the Default project: Campaigns holds an amount. Campaigns are
    // graph entities behind their gate, as a server's start-up and the settings leave them.
    let platform = &api.t.app.platform;
    let system = wrapt_core::Ctx::system("projects.api_tests", platform.clock.clone());
    platform
        .graph
        .sync_registry(api.t.test.db(), &system)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO settings.value (key, value, version, updated_by, updated_at) \
         VALUES ('campaigns.enabled', $1, 1, $2, $3)",
    )
    .bind(json!({"all": true, "groups": [], "users": [], "percentage": 0}))
    .bind(json!({"type": "user", "user_id": support::MAYA}))
    .bind(platform.clock.now())
    .execute(api.t.test.admin())
    .await
    .unwrap();
    platform.settings.load().await.unwrap();
    let (status, body) = answer(api.maya.request(
        "POST",
        "/api/v1/campaigns",
        Some(
            json!({"name": "Launch", "budget_planned": {"amount_minor": 1000, "currency": "USD"}}),
        ),
    ))
    .await;
    assert_eq!(status, 201, "{body}");
    // The guards are registered (no `projects.currency_guards_missing`) and the amount blocks.
    let (status, body) = answer(change(json!({"currency": "EUR"}))).await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["code"], "project.currency_has_amounts", "{body}");
    assert_eq!(body["module"], "campaigns", "{body}");
    // Acknowledged, the change goes through and both modules read the new currency.
    let (status, body) = answer(change(
        json!({"currency": "EUR", "acknowledge_relabel": true}),
    ))
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["currency"], "EUR");
    let (status, body) = answer(api.maya.request("GET", "/api/v1/campaigns/currency", None)).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["currency"], "EUR");
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn activation_lists_tasks_while_rows_wait_for_a_project_and_not_after_the_backfill() {
    let api = SettingsApi::new().await;
    let platform = &api.t.app.platform;
    let cx = wrapt_core::Ctx::system("test", platform.clock.clone());
    let listed = |body: &Value| {
        body["not_ready"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["what"] == "tasks")
    };
    // Tasks has no row waiting in a fresh database (the columns are NOT NULL since PJ8a).
    let body = api
        .problem(api.maya.request("POST", ACTIVATE, None), 409, "conflict")
        .await;
    assert!(!listed(&body), "{body}");

    // A null project on a label brings it back (pre-contract shape: the job still serves held
    // tables and resumability, so the column is nullable again for this test).
    sqlx::query("ALTER TABLE tasks.label ALTER COLUMN project_id DROP NOT NULL")
        .execute(api.t.test.admin())
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO tasks.label (id, name, color, created_by, project_id) SELECT gen_random_uuid(), 'legacy', '#888888', id, '01930000-0000-7000-8000-00000000de01' FROM identity.\"user\" LIMIT 1",
    )
    .execute(api.t.test.admin())
    .await
    .unwrap();
    sqlx::query("UPDATE tasks.label SET project_id = NULL")
        .execute(api.t.test.admin())
        .await
        .unwrap();
    let body = api
        .problem(api.maya.request("POST", ACTIVATE, None), 409, "conflict")
        .await;
    assert!(listed(&body), "{body}");

    // ... and the backfill takes it off the list again.
    wrapt_tasks::TasksProjectBackfill::new(platform.db.clone(), platform.graph.clone())
        .backfill(&cx, || false)
        .await
        .unwrap();
    let body = api
        .problem(api.maya.request("POST", ACTIVATE, None), 409, "conflict")
        .await;
    assert!(!listed(&body), "{body}");
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn activation_lists_notes_while_rows_wait_for_a_project_and_not_after_the_backfill() {
    let api = SettingsApi::new().await;
    let platform = &api.t.app.platform;
    let cx = wrapt_core::Ctx::system("test", platform.clock.clone());
    let listed = |body: &Value| {
        body["not_ready"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["what"] == "notes")
    };
    let body = api
        .problem(api.maya.request("POST", ACTIVATE, None), 409, "conflict")
        .await;
    assert!(!listed(&body), "{body}");

    // A space without a project (an old row) makes the module not adopted ... (pre-contract
    // shape: the column is nullable again for this test).
    sqlx::query("ALTER TABLE notes.space ALTER COLUMN project_id DROP NOT NULL")
        .execute(api.t.test.admin())
        .await
        .unwrap();
    let space = sqlx::query_scalar::<_, uuid::Uuid>(
        "INSERT INTO notes.space (id, name, kind, rank, created_at, created_by, created_via, updated_at, updated_by, updated_via)
         SELECT gen_random_uuid(), 'legacy', 'workspace', 'a0', now(), id, '{}', now(), id, '{}' FROM identity.\"user\" LIMIT 1
         RETURNING id",
    )
    .fetch_one(api.t.test.admin())
    .await
    .unwrap();
    sqlx::query("UPDATE notes.space SET project_id = NULL WHERE id = $1")
        .bind(space)
        .execute(api.t.test.admin())
        .await
        .unwrap();
    let body = api
        .problem(api.maya.request("POST", ACTIVATE, None), 409, "conflict")
        .await;
    assert!(listed(&body), "{body}");

    // ... and the backfill brings it back to ready.
    wrapt_notes::NotesProjectBackfill::new(platform.db.clone(), platform.graph.clone())
        .backfill(&cx, || false)
        .await
        .unwrap();
    let body = api
        .problem(api.maya.request("POST", ACTIVATE, None), 409, "conflict")
        .await;
    assert!(!listed(&body), "{body}");
}

/// CP3a: every bootstrap project carries its currency (the CRM reads it from here instead of
/// `Pipeline.currency`), and a currency change shows on the next bootstrap.
#[tokio::test]
async fn bootstrap_projects_carry_their_currency() {
    let api = SettingsApi::new().await;
    let (body, _) = api
        .check(api.maya.request("GET", BOOTSTRAP, None), 200)
        .await;
    assert_eq!(body["projects"][0]["currency"], "USD", "{body}");
    let response = support::send(
        &api.app,
        api.maya.request(
            "POST",
            &format!("{PROJECTS}/default:changeCurrency"),
            Some(json!({"currency": "EUR", "acknowledge_relabel": true})),
        ),
        None,
    )
    .await;
    assert_eq!(response.status().as_u16(), 200);
    for browser in [&api.maya, &api.tom] {
        let (body, _) = api
            .check(browser.request("GET", BOOTSTRAP, None), 200)
            .await;
        let projects = body["projects"].as_array().unwrap();
        assert!(!projects.is_empty());
        assert!(projects.iter().all(|p| p["currency"] == "EUR"), "{body}");
    }
}

/// CP3c: a database with a deal that still holds a value from the retired per-unit rate starts,
/// and the start-up report carries the count it logs; a clean database reports none.
#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn startup_reports_fallback_priced_deals_and_starts() {
    let api = SettingsApi::new().await;
    let t = &api.t;
    let cx = wrapt_core::Ctx::system("test", t.clock.clone());
    t.app
        .jobs
        .sync(t.test.db(), &cx, wrapt_jobs::Generation(1))
        .await
        .unwrap();
    assert_eq!(
        t.app
            .startup_checks(None)
            .await
            .unwrap()
            .fallback_priced_deals,
        0
    );
    store_a_priced_deal(t).await;
    sqlx::query(
        "UPDATE projects.project SET currency = 'USD', currency_initialized = true \
         WHERE slug = 'default'",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
    // Typed values are nobody's leftovers: a fresh pipeline assumes no pricing model.
    let typed = t.app.startup_checks(None).await.unwrap();
    assert_eq!(typed.fallback_priced_deals, 0);
    // In a pipeline priced from Stripe, the stored deal has no price and no typed flag.
    sqlx::query("UPDATE crm.pipeline SET value_mode = 'stripe' WHERE slug = 'sales'")
        .execute(t.test.admin())
        .await
        .unwrap();
    let report = t.app.startup_checks(None).await.unwrap();
    assert_eq!(report.fallback_priced_deals, 1);
    let message = wrapt_app::fallback_priced_deals_message(1).unwrap();
    assert!(
        message.contains('1') && message.contains("pricing"),
        "{message}"
    );
    assert_eq!(wrapt_app::fallback_priced_deals_message(0), None);
}
