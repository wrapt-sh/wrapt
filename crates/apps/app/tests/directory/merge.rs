//! Merges in the Directory (ADR-0126 section 8, plan DR5b task 4, design D7). The CRM's merge
//! endpoint runs the people's and organizations' graph merge through the Directory; an
//! administrator may merge in the Directory itself (a Web-only person into a CRM person), and the
//! CRM, which holds the legacy rows, moves its own facets from `directory.*.merged`, idempotently
//! by the merge record id, also when the events are gone. Needs `WRAPT_TEST_DATABASE_URL`.

use std::sync::Arc;

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::principal::{
    DataClassSet, Principal, PrincipalKind, Role, Scope, ScopeLevel, ScopeSet,
};
use wrapt_core::time::Clock;
use wrapt_core::{Actor, Ctx};
use wrapt_crm_api::{CreateCompany, CreateDeal, CreatePerson, CrmService, MergePerson};
use wrapt_db::{Schema, Tx};
use wrapt_directory::DriftMode;
use wrapt_directory_api::{
    AssertionMethod, CreationPolicy, DirectoryError, DirectoryMerges, EnsurePerson,
    OrganizationLink,
};
use wrapt_plugins_api::PluginState;
use wrapt_projects_api::DEFAULT_PROJECT_ID;

use crate::r2_world::id_of;
use crate::support::{self, MAYA, TestApp};

pub(crate) struct W {
    pub(crate) t: TestApp,
    pub(crate) cx: Ctx,
    pub(crate) admin: Ctx,
    pub(crate) crm: Arc<dyn CrmService>,
}

fn body<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

pub(crate) async fn world() -> W {
    prepare(support::app_with(Vec::new()).await).await
}

/// As [`world`], with an in-memory object store behind Files (the Meetings purge needs it).
pub(crate) async fn world_with_files() -> W {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    support::grant_platform_roles(&test).await;
    let config = support::config(&test, &[]);
    let files: Arc<dyn wrapt_files::ObjectStore> =
        Arc::new(wrapt_files::store::memory::MemoryStore::new());
    let t = support::build_with_files(
        test,
        config,
        Some((files, wrapt_files::FilesConfig::new("hns-test"))),
    )
    .await;
    prepare(t).await
}

/// The registries, the fixture people and the CRM over an app that was just built.
pub(crate) async fn prepare(t: TestApp) -> W {
    support::sync_jobs(&t).await;
    support::load_fixture_people(&t).await;
    let cx = Ctx::system("merge.tests", t.app.platform.clock.clone());
    t.app
        .platform
        .graph
        .sync_registry(t.test.db(), &cx)
        .await
        .unwrap();
    let crm = wrapt_app::modules::crm::service(&t.app.platform);
    let admin = session(&t, Role::Admin, None);
    W { t, cx, admin, crm }
}

/// A session of Maya with `role` (an admin reads every data class).
pub(crate) fn session(t: &TestApp, role: Role, kind: Option<PrincipalKind>) -> Ctx {
    let clock: Arc<dyn Clock> = t.clock.clone();
    let principal = Principal::new(MAYA, role, kind.unwrap_or(PrincipalKind::Session))
        .with_auth_time(clock.now())
        .with_data_classes(DataClassSet::ALL);
    Ctx::builder(Actor::User { user_id: MAYA }, principal, clock)
        .build()
        .unwrap()
}

impl W {
    pub(crate) async fn person(&self, name: &str, email: &str) -> (String, Uuid) {
        let person: CreatePerson =
            body(json!({"full_name": name, "emails": [{"email": email, "primary": true}]}));
        let key = self.crm.create_person(&self.cx, person).await.unwrap().key;
        let id = id_of(&self.t, &key).await;
        (key, id)
    }

    pub(crate) async fn company(&self, name: &str, domain: &str) -> (String, Uuid) {
        let body: CreateCompany =
            serde_json::from_value(json!({"name": name, "domains": [domain]})).unwrap();
        let key = self.crm.create_company(&self.cx, body).await.unwrap().key;
        let id = id_of(&self.t, &key).await;
        (key, id)
    }

    /// A person only a plugin other than the CRM knows: `ensure_person` as `plugin`.
    pub(crate) async fn web_person(&self, plugin: &str, email: &str) -> Uuid {
        let writer = wrapt_app::modules::directory::writer_for(&self.t.app.platform, plugin);
        let mut tx = Tx::begin(
            self.t.test.db(),
            Schema::parse(if plugin == "web-analytics" {
                "web"
            } else {
                plugin
            })
            .unwrap(),
            &self.cx,
        )
        .await
        .unwrap();
        let out = writer
            .ensure_person(
                &mut tx,
                &EnsurePerson {
                    project: DEFAULT_PROJECT_ID,
                    email: email.to_owned(),
                    display_name: Some("Wes Webonly".to_owned()),
                    policy: CreationPolicy::Always,
                    method: AssertionMethod::Form,
                    organization: OrganizationLink::None,
                },
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        out.person.expect("created").id
    }

    pub(crate) async fn count(&self, sql: &str) -> i64 {
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
            .fetch_one(self.t.test.admin())
            .await
            .unwrap()
    }

    async fn text(&self, sql: &str, id: Uuid) -> String {
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
            .bind(id)
            .fetch_one(self.t.test.admin())
            .await
            .unwrap()
    }

    pub(crate) async fn events(&self, kind: &str) -> i64 {
        self.count(&format!(
            "SELECT count(*) FROM events.outbox WHERE type = '{kind}'"
        ))
        .await
    }

    pub(crate) async fn drain(&self) -> wrapt_testkit::events::DrainReport {
        wrapt_testkit::events::drain(&self.t.app.platform.events, self.t.test.db())
            .await
            .unwrap()
    }

    pub(crate) fn merges(&self) -> Arc<dyn DirectoryMerges> {
        wrapt_app::modules::directory::merges(&self.t.app.platform)
    }
}

pub(crate) async fn force_state(t: &TestApp, id: &str, state: PluginState) {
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

/// The graph row of an entity: `(state, merged_into)`.
async fn graph_state(w: &W, id: Uuid) -> (String, Option<Uuid>) {
    sqlx::query_as("SELECT state, merged_into FROM graph.entity WHERE id = $1")
        .bind(id)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap()
}

/// The Directory's row of a person: `(status, merged_into)`.
async fn dir_person(w: &W, id: Uuid) -> (String, Option<Uuid>) {
    sqlx::query_as("SELECT status, merged_into FROM directory.person WHERE id = $1")
        .bind(id)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap()
}

/// The current owner of an address in the Directory and the plugins asserting it.
async fn email_owner(w: &W, email: &str) -> (Uuid, Vec<String>) {
    let row = sqlx::query(
        "SELECT i.entity_id, \
                array(SELECT a.source_plugin FROM directory.identifier_assertion a \
                      WHERE a.identifier_id = i.id AND a.valid_to IS NULL ORDER BY 1) AS sources \
         FROM directory.identifier i \
         WHERE i.kind = 'email' AND i.value_norm = $1 AND i.valid_to IS NULL",
    )
    .bind(email)
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    (row.get("entity_id"), row.get("sources"))
}

/// A merge through the CRM's endpoint runs in the Directory: the Directory's merge record carries
/// the CRM record's id, the graph and the Directory's rows are merged, the identifiers are on the
/// survivor, and the Directory and the CRM each emit their one merged event.
#[tokio::test]
async fn crm_merge_runs_in_the_directory() {
    let w = world().await;
    let (loser_key, loser) = w.person("Lena Loser", "lena@runs.example").await;
    let (survivor_key, survivor) = w.person("Sam Survivor", "sam@runs.example").await;
    w.crm
        .merge_person(
            &w.admin,
            &loser_key,
            body::<MergePerson>(json!({"into": survivor_key})),
            None,
        )
        .await
        .unwrap();

    let record: Uuid =
        sqlx::query_scalar("SELECT id FROM crm.merge_record WHERE entity = 'person'")
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(
        w.count(&format!(
            "SELECT count(*) FROM directory.merge_record WHERE id = '{record}' \
             AND from_id = '{loser}' AND into_id = '{survivor}' AND entity = 'person'"
        ))
        .await,
        1,
        "one Directory record with the CRM record's id"
    );
    assert_eq!(
        w.count("SELECT count(*) FROM directory.merge_record").await,
        1
    );
    assert_eq!(
        graph_state(&w, loser).await,
        ("merged".to_owned(), Some(survivor))
    );
    assert_eq!(
        dir_person(&w, loser).await,
        ("merged".to_owned(), Some(survivor))
    );
    let (owner, sources) = email_owner(&w, "lena@runs.example").await;
    assert_eq!(owner, survivor, "the loser's address is the survivor's");
    assert_eq!(sources, vec!["crm".to_owned()]);
    assert_eq!(w.events("directory.person.merged").await, 1);
    assert_eq!(w.events("crm.person.merged").await, 1);
    let payload: Value = sqlx::query_scalar(
        "SELECT payload FROM events.outbox WHERE type = 'directory.person.merged'",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(payload["merge_record_id"], json!(record));
    assert!(
        !payload.to_string().contains("example"),
        "no values: {payload}"
    );

    // The consumer finds the CRM's record and does nothing more.
    let report = w.drain().await;
    assert_eq!(report.parked["crm.directory_merged"], 0, "{report:?}");
    assert_eq!(w.events("crm.person.merged").await, 1);
    assert_eq!(w.count("SELECT count(*) FROM crm.merge_record").await, 1);

    // The Directory's rows equal the CRM's after the merge.
    let drift = wrapt_app::modules::directory::drift_checker(&w.t.app.platform)
        .check(&w.cx, DriftMode::Full)
        .await
        .unwrap();
    assert_eq!(drift.drift, 0, "{drift:?}");
}

/// A Web-only person merged into a CRM person by an administrator through the Directory: the
/// graph and the Directory merge with the identifiers moved with their sources; the CRM's
/// consumer then updates the legacy rows it holds, writes its record with the same id and emits
/// its v1 event once. An organization merge with a deal on each side keeps the survivor's deal.
#[tokio::test]
async fn cross_source_merge() {
    let w = world().await;
    let (_, survivor) = w.person("Sam Survivor", "sam@cross.example").await;
    let loser = w.web_person("web-analytics", "wes@cross.example").await;
    let done = w
        .merges()
        .merge_person(&w.admin, loser, survivor)
        .await
        .unwrap();

    assert_eq!(
        graph_state(&w, loser).await,
        ("merged".to_owned(), Some(survivor))
    );
    assert_eq!(
        dir_person(&w, loser).await,
        ("merged".to_owned(), Some(survivor))
    );
    let (owner, sources) = email_owner(&w, "wes@cross.example").await;
    assert_eq!(owner, survivor);
    assert_eq!(
        sources,
        vec!["web-analytics".to_owned()],
        "the source stays with the value"
    );
    let sources: Vec<String> =
        sqlx::query_scalar("SELECT unnest(sources) FROM directory.person WHERE id = $1")
            .bind(survivor)
            .fetch_all(w.t.test.admin())
            .await
            .unwrap();
    assert!(sources.contains(&"web-analytics".to_owned()) && sources.contains(&"crm".to_owned()));
    assert_eq!(
        w.count(&format!(
            "SELECT count(*) FROM directory.merge_record WHERE id = '{}' \
             AND undo_until > at + interval '89 days'",
            done.merge_record
        ))
        .await,
        1
    );
    assert_eq!(w.events("directory.person.merged").await, 1);
    // The CRM has not heard yet: its legacy row is as it was.
    assert_eq!(
        w.text("SELECT status FROM crm.person WHERE id = $1", loser)
            .await,
        "active"
    );
    assert_eq!(w.events("crm.person.merged").await, 0);

    let report = w.drain().await;
    assert_eq!(report.handled["crm.directory_merged"], 1, "{report:?}");
    assert_eq!(
        w.text("SELECT status FROM crm.person WHERE id = $1", loser)
            .await,
        "merged"
    );
    assert_eq!(
        w.text(
            "SELECT merged_into_id::text FROM crm.person WHERE id = $1",
            loser
        )
        .await,
        survivor.to_string()
    );
    assert_eq!(
        w.text(
            "SELECT person_id::text FROM crm.person_email WHERE email = 'wes@cross.example' \
             AND $1 = $1",
            loser
        )
        .await,
        survivor.to_string(),
        "the legacy address moved"
    );
    assert_eq!(
        w.count(&format!(
            "SELECT count(*) FROM crm.merge_record WHERE id = '{}' AND from_id = '{loser}' \
             AND into_id = '{survivor}' AND entity = 'person'",
            done.merge_record
        ))
        .await,
        1
    );
    assert_eq!(w.events("crm.person.merged").await, 1);

    // Two organizations, a deal on each side: the survivor's deal stays, the other is merged.
    let (a_key, a) = w.company("Alpha Works", "alpha-cross.example").await;
    let (b_key, b) = w.company("Beta Works", "beta-cross.example").await;
    for key in [&a_key, &b_key] {
        w.crm
            .create_deal(&w.cx, body::<CreateDeal>(json!({"company": key})))
            .await
            .unwrap();
    }
    let done = w.merges().merge_organization(&w.admin, a, b).await.unwrap();
    assert_eq!(done.loser_ref, a_key);
    assert_eq!(graph_state(&w, a).await, ("merged".to_owned(), Some(b)));
    let report = w.drain().await;
    assert_eq!(report.handled["crm.directory_merged"], 1, "{report:?}");
    assert_eq!(
        w.text("SELECT status FROM crm.company WHERE id = $1", a)
            .await,
        "merged"
    );
    assert_eq!(
        w.count(&format!(
            "SELECT count(*) FROM crm.deal WHERE company_id = '{b}' AND status <> 'merged'"
        ))
        .await,
        1,
        "one open deal remains on the survivor"
    );
    assert_eq!(
        w.count(&format!(
            "SELECT count(*) FROM crm.deal WHERE company_id = '{a}' AND status <> 'merged'"
        ))
        .await,
        0
    );
    assert_eq!(
        w.count(&format!(
            "SELECT count(*) FROM crm.merge_record WHERE id = '{}' AND entity = 'company'",
            done.merge_record
        ))
        .await,
        1
    );
    assert_eq!(w.events("crm.company.merged").await, 1);
    let drift = wrapt_app::modules::directory::drift_checker(&w.t.app.platform)
        .check(&w.cx, DriftMode::Full)
        .await
        .unwrap();
    assert_eq!(drift.drift, 0, "{drift:?}");
}

/// The same `directory.person.merged` delivered twice, and the reconciler after it, move nothing
/// twice and emit one v1 event.
#[tokio::test]
async fn facet_moves_idempotent_by_merge_record() {
    let w = world().await;
    let (_, survivor) = w.person("Sam Survivor", "sam@twice.example").await;
    let loser = w.web_person("web-analytics", "wes@twice.example").await;
    let done = w
        .merges()
        .merge_person(&w.admin, loser, survivor)
        .await
        .unwrap();
    let report = w.drain().await;
    assert_eq!(report.handled["crm.directory_merged"], 1, "{report:?}");
    let version: i64 = sqlx::query_scalar("SELECT version FROM crm.person WHERE id = $1")
        .bind(survivor)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    let moved: Value = sqlx::query_scalar("SELECT moved FROM crm.merge_record WHERE id = $1")
        .bind(done.merge_record)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();

    // Delivered again: the consumer's cursor and its dedupe row are gone, the event is handled.
    sqlx::query("UPDATE events.consumer SET last_feed_seq = 0 WHERE name = 'crm.directory_merged'")
        .execute(w.t.test.admin())
        .await
        .unwrap();
    sqlx::query("DELETE FROM crm.processed_event WHERE consumer = 'crm.directory_merged'")
        .execute(w.t.test.admin())
        .await
        .unwrap();
    let report = w.drain().await;
    assert_eq!(report.handled["crm.directory_merged"], 1, "{report:?}");
    // And the reconciler, from the start.
    let progress = wrapt_app::modules::crm::directory_merged(&w.t.app.platform)
        .run(&w.cx, 0)
        .await
        .unwrap();
    assert_eq!(progress.seen, 1, "{progress:?}");
    assert_eq!(progress.applied, 0, "{progress:?}");

    assert_eq!(w.count("SELECT count(*) FROM crm.merge_record").await, 1);
    assert_eq!(w.events("crm.person.merged").await, 1);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT version FROM crm.person WHERE id = $1")
            .bind(survivor)
            .fetch_one(w.t.test.admin())
            .await
            .unwrap(),
        version
    );
    assert_eq!(
        sqlx::query_scalar::<_, Value>("SELECT moved FROM crm.merge_record WHERE id = $1")
            .bind(done.merge_record)
            .fetch_one(w.t.test.admin())
            .await
            .unwrap(),
        moved
    );
}

/// A member, an agent and a scoped token without admin are refused; nothing changes.
#[tokio::test]
async fn merge_refused_for_non_admin() {
    let w = world().await;
    let (_, survivor) = w.person("Sam Survivor", "sam@refused.example").await;
    let loser = w.web_person("web-analytics", "wes@refused.example").await;
    let scoped = {
        let clock: Arc<dyn Clock> = w.t.clock.clone();
        let scopes: ScopeSet = [Scope::Module {
            module: "crm".parse().unwrap(),
            level: ScopeLevel::Write,
        }]
        .into_iter()
        .collect();
        let principal = Principal::new(MAYA, Role::Admin, PrincipalKind::Pat)
            .with_auth_time(clock.now())
            .with_data_classes(DataClassSet::ALL)
            .with_scopes(scopes);
        Ctx::builder(Actor::User { user_id: MAYA }, principal, clock)
            .build()
            .unwrap()
    };
    let callers = [
        ("member", session(&w.t, Role::Member, None)),
        (
            "agent",
            session(&w.t, Role::Admin, Some(PrincipalKind::Agent)),
        ),
        ("scoped token", scoped),
    ];
    for (who, cx) in callers {
        let merges = w.merges();
        assert_eq!(
            merges.merge_person(&cx, loser, survivor).await.unwrap_err(),
            DirectoryError::Forbidden,
            "{who}"
        );
    }
    assert_eq!(graph_state(&w, loser).await, ("active".to_owned(), None));
    assert_eq!(dir_person(&w, loser).await, ("active".to_owned(), None));
    assert_eq!(
        w.count("SELECT count(*) FROM directory.merge_record").await,
        0
    );
    assert_eq!(w.count("SELECT count(*) FROM crm.merge_record").await, 0);
    assert_eq!(w.events("directory.person.merged").await, 0);
    assert_eq!(w.events("crm.person.merged").await, 0);
    let (owner, _) = email_owner(&w, "wes@refused.example").await;
    assert_eq!(owner, loser);
}

/// The CRM is off while a Directory merge happens, the events are trimmed past the consumer's
/// cursor (a `consumer_gap` row records it); when the CRM is enabled the reconciler applies the
/// moves.
#[tokio::test]
async fn crm_facet_moves_after_events_expired() {
    let w = world().await;
    let (_, survivor) = w.person("Sam Survivor", "sam@expired.example").await;
    let loser = w.web_person("web-analytics", "wes@expired.example").await;
    force_state(&w.t, "crm", PluginState::Disabled).await;
    let done = w
        .merges()
        .merge_person(&w.admin, loser, survivor)
        .await
        .unwrap();
    // The consumer is held: the event is published and stays unprocessed.
    let report = w.drain().await;
    assert_eq!(report.handled["crm.directory_merged"], 0, "{report:?}");
    sqlx::query(
        "UPDATE events.outbox SET occurred_at = '2026-08-01 00:00:00+00' WHERE type LIKE 'directory.%'",
    )
    .execute(w.t.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO events.consumer (name, last_feed_seq) VALUES ('crm.directory_merged', 0) \
         ON CONFLICT (name) DO UPDATE SET last_feed_seq = 0",
    )
    .execute(w.t.test.admin())
    .await
    .unwrap();
    wrapt_events::maintenance::maintain_for_gated(
        w.t.test.admin(),
        &wrapt_events::maintenance::PartitionsConfig::default(),
        "2026-10-19".parse().unwrap(),
        &[],
        &["crm.directory_merged".to_owned()],
    )
    .await
    .unwrap();
    assert_eq!(w.events("directory.person.merged").await, 0, "trimmed");
    assert_eq!(
        w.count("SELECT count(*) FROM events.consumer_gap WHERE consumer = 'crm.directory_merged'")
            .await,
        1
    );

    force_state(&w.t, "crm", PluginState::Enabled).await;
    let p = &w.t.app.platform;
    wrapt_app::modules::crm::request_directory_merged(p, p.clock.now())
        .await
        .unwrap();
    assert_eq!(
        w.count("SELECT count(*) FROM jobs.job WHERE kind = 'crm.directory_merged_reconcile'")
            .await,
        1,
        "the enable step queues a reconciliation"
    );
    assert_eq!(
        w.text("SELECT status FROM crm.person WHERE id = $1", loser)
            .await,
        "active"
    );
    let progress = wrapt_app::modules::crm::directory_merged(p)
        .run(&w.cx, 0)
        .await
        .unwrap();
    assert_eq!(progress.applied, 1, "{progress:?}");
    assert_eq!(
        w.text("SELECT status FROM crm.person WHERE id = $1", loser)
            .await,
        "merged"
    );
    assert_eq!(
        w.count(&format!(
            "SELECT count(*) FROM crm.merge_record WHERE id = '{}'",
            done.merge_record
        ))
        .await,
        1
    );
    assert_eq!(w.events("crm.person.merged").await, 1);
    let again = wrapt_app::modules::crm::directory_merged(p)
        .run(&w.cx, 0)
        .await
        .unwrap();
    assert_eq!(again.applied, 0, "{again:?}");
}
