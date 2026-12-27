//! Release R2's creation without the CRM and the CRM's adoption of it (ADR-0126 section 15, plan
//! DR5b tasks 2 and 3, design D4 and D6). A person a plugin other than the CRM creates is written
//! by the Directory: `directory.*` rows and, in the same transaction, the legacy CRM base rows
//! with `origin = 'directory'` that the previous release (R1) reads. The CRM adopts such a record
//! when it runs: through its held consumer and through the reconciler that pages the Directory,
//! which also covers events retention trimmed. Needs `WRAPT_TEST_DATABASE_URL`.

use std::sync::Arc;

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::principal::{DataClassSet, Principal, PrincipalKind, Role};
use wrapt_core::time::Clock;
use wrapt_core::{Actor, Ctx};
use wrapt_crm_api::{CreateCompany, CrmError, CrmService, SubjectIdentifiers};
use wrapt_db::{Schema, Tx};
use wrapt_directory::DriftMode;
use wrapt_directory_api::{
    AssertionMethod, CreationPolicy, EnsurePerson, Ensured, OrganizationLink,
};
use wrapt_plugins_api::PluginState;
use wrapt_projects_api::DEFAULT_PROJECT_ID;

use crate::r2_world::id_of;
use crate::support::{self, MAYA, TestApp, r2_shape};

struct W {
    t: TestApp,
    cx: Ctx,
    crm: Arc<dyn CrmService>,
}

async fn world() -> W {
    let t = support::app_with(Vec::new()).await;
    support::sync_jobs(&t).await;
    support::load_fixture_people(&t).await;
    let cx = Ctx::system("reverse-write.tests", t.app.platform.clock.clone());
    t.app
        .platform
        .graph
        .sync_registry(t.test.db(), &cx)
        .await
        .unwrap();
    let crm = wrapt_app::modules::crm::service(&t.app.platform);
    W { t, cx, crm }
}

impl W {
    async fn company(&self, name: &str, domain: &str) -> String {
        let body: CreateCompany =
            serde_json::from_value(json!({"name": name, "domains": [domain]})).unwrap();
        self.crm.create_company(&self.cx, body).await.unwrap().key
    }

    /// `ensure_person` as `plugin` would call it, in its own transaction.
    async fn ensure(&self, plugin: &str, email: &str, policy: CreationPolicy) -> Ensured {
        let writer = wrapt_app::modules::directory::writer_for(&self.t.app.platform, plugin);
        let schema = Schema::parse(plugin).unwrap();
        let mut tx = Tx::begin(self.t.test.db(), schema, &self.cx).await.unwrap();
        let out = writer
            .ensure_person(
                &mut tx,
                &EnsurePerson {
                    project: DEFAULT_PROJECT_ID,
                    email: email.to_owned(),
                    display_name: Some("Una Reverse".to_owned()),
                    policy,
                    method: AssertionMethod::Form,
                    organization: OrganizationLink::ByDomain,
                },
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        out
    }

    async fn scalar<T>(&self, sql: &str, id: Uuid) -> T
    where
        T: for<'r> sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres> + Send + Unpin,
    {
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
            .bind(id)
            .fetch_one(self.t.test.admin())
            .await
            .unwrap()
    }

    async fn count(&self, sql: &str) -> i64 {
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
            .fetch_one(self.t.test.admin())
            .await
            .unwrap()
    }

    async fn origin(&self, id: Uuid) -> String {
        self.scalar("SELECT origin FROM crm.person WHERE id = $1", id)
            .await
    }

    async fn key_of(&self, id: Uuid) -> String {
        let number: i64 = self
            .scalar("SELECT number FROM graph.entity WHERE id = $1", id)
            .await;
        format!("P-{number}")
    }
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

async fn versions(w: &W, ids: &[Uuid]) -> Vec<i64> {
    let mut out = Vec::new();
    for id in ids {
        out.push(
            w.scalar::<i64>("SELECT version FROM crm.person WHERE id = $1", *id)
                .await,
        );
    }
    out
}

async fn drain(w: &W) -> wrapt_testkit::events::DrainReport {
    wrapt_testkit::events::drain(&w.t.app.platform.events, w.t.test.db())
        .await
        .unwrap()
}

/// Maya, an admin session that reads every data class (a masked address would hide the values the
/// tests compare).
fn admin(w: &W) -> Ctx {
    let clock: Arc<dyn Clock> = w.t.clock.clone();
    let principal = Principal::new(MAYA, Role::Admin, PrincipalKind::Session)
        .with_auth_time(clock.now())
        .with_data_classes(DataClassSet::ALL);
    Ctx::builder(Actor::User { user_id: MAYA }, principal, clock)
        .build()
        .unwrap()
}

async fn get(w: &W, uri: &str) -> (u16, String) {
    let app = support::http_app(&w.t);
    let cookie = support::sign_in(&app, MAYA).await;
    let res = support::send(&app, support::get_with(uri, &cookie), None).await;
    let status = res.status().as_u16();
    (status, support::body_text(res).await)
}

/// What the previous release's read code does with a record the Directory created: the CRM's
/// tolerant reads hide it, the CRM's privacy find and export see it, and neither the back-fill
/// nor a full drift run counts it (it is the Directory's: no `crm` source is asserted for it).
/// After the CRM adopts it, the CRM's reads return what the Directory holds.
#[tokio::test]
async fn reverse_dual_write_keeps_r1_readable() {
    let w = world().await;
    let (system, admin) = (w.cx.clone(), admin(&w));
    let company = w.company("Reverse Works", "reverse.example").await;
    let org = id_of(&w.t, &company).await;
    let out = w
        .ensure("campaigns", "una@reverse.example", CreationPolicy::Always)
        .await;
    let person = out.person.expect("created");
    assert!(person.created);
    assert_eq!(out.organization.map(|o| o.id), Some(org));
    let key = w.key_of(person.id).await;

    // The legacy rows R1 reads.
    assert_eq!(w.origin(person.id).await, "directory");
    let email = sqlx::query(
        "SELECT email, match_key, is_primary, source FROM crm.person_email WHERE person_id = $1",
    )
    .bind(person.id)
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(email.get::<String, _>("email"), "una@reverse.example");
    assert_eq!(email.get::<String, _>("source"), "directory");
    let affiliation = sqlx::query(
        "SELECT company_id, is_current, source FROM crm.affiliation WHERE person_id = $1",
    )
    .bind(person.id)
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(affiliation.get::<Uuid, _>("company_id"), org);
    assert!(affiliation.get::<bool, _>("is_current"));

    // R1's tolerant reads hide the unadopted record: by key, in the list, over HTTP.
    assert!(matches!(
        w.crm.person(&admin, &key).await,
        Err(CrmError::NotFound)
    ));
    let (status, list) = get(&w, "/api/v1/people").await;
    assert_eq!(status, 200, "{list}");
    assert!(!list.contains(&format!("\"{key}\"")), "{list}");
    // R1's privacy find and export see it.
    let privacy = wrapt_app::modules::crm::privacy(&w.t.app.platform);
    let subject = SubjectIdentifiers {
        emails: vec!["una@reverse.example".to_owned()],
        person_refs: Vec::new(),
    };
    assert!(!privacy.find(&system, &subject).await.unwrap().is_empty());
    let bundle = serde_json::to_string(&privacy.export(&system, &subject).await.unwrap()).unwrap();
    assert!(bundle.contains("una@reverse.example"), "{bundle}");

    // The back-fill and a full drift run leave it alone: no `crm` source, nothing to report.
    let p = &w.t.app.platform;
    wrapt_app::modules::crm::directory_backfill(p)
        .run(&system, 0, || false)
        .await
        .unwrap();
    let report = wrapt_app::modules::directory::drift_checker(p)
        .check(&system, DriftMode::Full)
        .await
        .unwrap();
    assert_eq!(report.drift, 0, "{report:?}");
    let sources: Vec<String> =
        sqlx::query_scalar("SELECT unnest(sources) FROM directory.person WHERE id = $1")
            .bind(person.id)
            .fetch_all(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(sources, vec!["campaigns".to_owned()]);
    assert_eq!(w.origin(person.id).await, "directory");

    // After adoption the CRM reads what the Directory holds.
    let done = wrapt_app::modules::crm::directory_adopt(p)
        .run(&system, 0)
        .await
        .unwrap();
    assert_eq!(done.adopted, 1);
    let adopted = w.crm.person(&admin, &key).await.unwrap();
    let held = wrapt_directory::DirectoryReader::new(p.db.clone());
    let stored = wrapt_directory_api::DirectoryReads::person(&held, &system, person.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(adopted.full_name, stored.row.display_name);
    assert_eq!(adopted.emails.len(), 1);
    assert_eq!(adopted.emails[0].email, "una@reverse.example");
    assert_eq!(adopted.companies.len(), 1);
    assert_eq!(adopted.companies[0].company.key, company);
    assert!(adopted.companies[0].is_current);
    let (status, list) = get(&w, "/api/v1/people").await;
    assert_eq!(status, 200, "{list}");
    assert!(list.contains(&key), "{list}");
    // The CRM now asserts the record too, and the graph link exists.
    assert!(stored.sources.contains(&"campaigns".to_owned()));
    let after = wrapt_directory_api::DirectoryReads::person(&held, &system, person.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        after.sources,
        vec!["campaigns".to_owned(), "crm".to_owned()]
    );
    assert_eq!(
        w.count(&format!(
            "SELECT count(*) FROM graph.link WHERE from_id = '{}' AND to_id = '{org}' AND kind = 'works_at'",
            person.id
        ))
        .await,
        1
    );
    // A second pass has nothing to adopt, and the report after adoption is still clean.
    let again = wrapt_app::modules::crm::directory_adopt(p)
        .run(&system, 0)
        .await
        .unwrap();
    assert_eq!(again.adopted, 0);
    let report = wrapt_app::modules::directory::drift_checker(p)
        .check(&system, DriftMode::Full)
        .await
        .unwrap();
    assert_eq!(report.drift, 0, "{report:?}");
}

/// The rows `ensure_person` writes equal the unadopted records of `fixtures/r2_shape.sql` part 2
/// column by column, apart from ids, numbers, timestamps, the actor, the source plugin, the
/// assertion method and data class, and the values of the record itself.
#[tokio::test]
async fn r2_records_match_the_fixture_shape() {
    let w = world().await;
    let company = w.company("Shape Works", "shape.example").await;
    let org = id_of(&w.t, &company).await;
    let id = w
        .ensure("campaigns", "una@shape.example", CreationPolicy::Always)
        .await
        .person
        .unwrap()
        .id;
    r2_shape::full(&w.t.test).await;

    /// `(table, where column, columns to leave out)`.
    const TABLES: [(&str, &str, &[&str]); 8] = [
        (
            "crm.person",
            "id",
            &[
                "id",
                "number",
                "created_at",
                "updated_at",
                "last_seen_at",
                "created_by",
                "updated_by",
                "created_via",
                "updated_via",
                "full_name",
            ],
        ),
        (
            "crm.person_email",
            "person_id",
            &["person_id", "email", "match_key", "created_at"],
        ),
        (
            "crm.affiliation",
            "person_id",
            &["person_id", "company_id", "created_at"],
        ),
        (
            "directory.person",
            "id",
            &[
                "id",
                "number",
                "created_at",
                "updated_at",
                "created_by",
                "updated_by",
                "created_via",
                "updated_via",
                "display_name",
                "sources",
            ],
        ),
        (
            "directory.identifier",
            "entity_id",
            &["id", "entity_id", "value_norm", "match_key", "valid_from"],
        ),
        (
            "directory.identifier_assertion",
            "identifier_id",
            &[
                "id",
                "identifier_id",
                "source_plugin",
                "method",
                "data_class",
                "valid_from",
                "asserted_by",
            ],
        ),
        (
            "directory.relation",
            "from_id",
            &["id", "from_id", "to_id", "valid_from"],
        ),
        (
            "directory.relation_assertion",
            "relation_id",
            &[
                "id",
                "relation_id",
                "source_plugin",
                "method",
                "valid_from",
                "asserted_by",
                "data_class",
            ],
        ),
    ];
    let fixture = r2_shape::UNADOPTED_PERSON;
    for (table, by, leave) in TABLES {
        // The child tables hang on the identifier or the relation of the person.
        let ids = |person: Uuid| -> String {
            match table {
                "directory.identifier_assertion" => {
                    format!("(SELECT id FROM directory.identifier WHERE entity_id = '{person}')")
                }
                "directory.relation_assertion" => {
                    format!("(SELECT id FROM directory.relation WHERE from_id = '{person}')")
                }
                _ => format!("('{person}')"),
            }
        };
        let sql = |person: Uuid| {
            let list = leave
                .iter()
                .map(|c| format!("'{c}'"))
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "SELECT (to_jsonb(t) - ARRAY[{list}])::text FROM {table} t WHERE {by} IN {} \
                 ORDER BY 1",
                ids(person)
            )
        };
        let mine: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql(id)))
            .fetch_all(w.t.test.admin())
            .await
            .unwrap();
        let theirs: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql(fixture)))
            .fetch_all(w.t.test.admin())
            .await
            .unwrap();
        assert!(!theirs.is_empty(), "{table}: the fixture has no row");
        assert_eq!(mine, theirs, "{table}");
    }
    // What the comparison leaves out still has the fixture's form: the actor is a recorded
    // actor, the address key is the CRM's, the source is the caller.
    let via: Value = w
        .scalar("SELECT created_via FROM crm.person WHERE id = $1", id)
        .await;
    let fixture_via: Value = w
        .scalar("SELECT created_via FROM crm.person WHERE id = $1", fixture)
        .await;
    let keys = |v: &Value| v["type"].clone();
    assert_eq!(keys(&via), keys(&fixture_via));
    assert_eq!(
        w.scalar::<String>(
            "SELECT match_key FROM crm.person_email WHERE person_id = $1",
            id
        )
        .await,
        wrapt_identifiers::normalize_email("una@shape.example")
            .unwrap()
            .match_key
    );
    assert_eq!(
        w.scalar::<Uuid>(
            "SELECT company_id FROM crm.affiliation WHERE person_id = $1",
            id
        )
        .await,
        org
    );
    let sources: Vec<String> =
        sqlx::query_scalar("SELECT unnest(sources) FROM directory.person WHERE id = $1")
            .bind(id)
            .fetch_all(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(sources, vec!["campaigns".to_owned()]);
}

/// A held consumer adopts a record once: replaying its event changes nothing, a record the CRM
/// created (or already adopted) is left as it is, and the origin is the one the creating plugin's
/// own CRM path would have used.
#[tokio::test]
async fn the_adoption_consumer_adopts_once_and_leaves_crm_records() {
    let w = world().await;
    let admin = admin(&w);
    w.company("Consumer Works", "consumer.example").await;
    let by_campaigns = w
        .ensure("campaigns", "una@consumer.example", CreationPolicy::Always)
        .await
        .person
        .unwrap()
        .id;
    let by_meetings = w
        .ensure("meetings", "uma@consumer.example", CreationPolicy::Always)
        .await
        .person
        .unwrap()
        .id;
    let own = w
        .crm
        .create_person(
            &admin,
            serde_json::from_value(json!({
                "full_name": "Own Person",
                "emails": [{"email": "own@consumer.example", "primary": true}],
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    let own_version: i64 = w
        .scalar(
            "SELECT version FROM crm.person WHERE id = $1",
            own.id.as_uuid(),
        )
        .await;
    let report = drain(&w).await;
    assert!(report.handled["crm.directory_adopt"] >= 3, "{report:?}");
    assert_eq!(report.parked["crm.directory_adopt"], 0, "{report:?}");
    // The origin the creating plugin's own CRM path gives: a person by an actor that is not a
    // loop run is `manual`, a meeting's participant `meeting`.
    assert_eq!(w.origin(by_campaigns).await, "manual");
    assert_eq!(w.origin(by_meetings).await, "meeting");
    // The adopted records changed once each; the CRM's own did not change.
    let updated = |id: Uuid| {
        format!(
            "SELECT count(*) FROM events.outbox WHERE type = 'crm.person.updated' \
             AND subject_id = '{id}'"
        )
    };
    assert_eq!(w.count(&updated(by_campaigns)).await, 1);
    assert_eq!(w.count(&updated(by_meetings)).await, 1);
    assert_eq!(w.count(&updated(own.id.as_uuid())).await, 0);
    assert_eq!(
        w.scalar::<i64>(
            "SELECT version FROM crm.person WHERE id = $1",
            own.id.as_uuid()
        )
        .await,
        own_version
    );
    let ids = [by_campaigns, by_meetings];
    let before = versions(&w, &ids).await;

    // Replay: the cursor goes back to the start and every event is delivered again.
    sqlx::query("UPDATE events.consumer SET last_feed_seq = 0 WHERE name = 'crm.directory_adopt'")
        .execute(w.t.test.admin())
        .await
        .unwrap();
    sqlx::query("DELETE FROM crm.processed_event WHERE consumer = 'crm.directory_adopt'")
        .execute(w.t.test.admin())
        .await
        .unwrap();
    let report = drain(&w).await;
    assert!(report.handled["crm.directory_adopt"] >= 3, "{report:?}");
    assert_eq!(versions(&w, &ids).await, before);
    assert_eq!(w.count(&updated(by_campaigns)).await, 1);
    assert_eq!(w.count(&updated(own.id.as_uuid())).await, 0);
}

/// The CRM is off while records are created through the Directory; retention trims the events
/// past the held consumer's cursor and records the loss in `events.consumer_gap`; when the CRM is
/// enabled the reconciler adopts every record all the same.
#[tokio::test]
async fn adoption_after_events_expired() {
    let w = world().await;
    let system = w.cx.clone();
    force_state(&w.t, "crm", PluginState::Disabled).await;
    let first = w
        .ensure("campaigns", "una@expired.example", CreationPolicy::Always)
        .await
        .person
        .unwrap()
        .id;
    let second = w
        .ensure("meetings", "uma@expired.example", CreationPolicy::Always)
        .await
        .person
        .unwrap()
        .id;
    // The consumer is held: its events are published and stay unprocessed.
    let report = drain(&w).await;
    assert_eq!(report.handled["crm.directory_adopt"], 0, "{report:?}");
    assert_eq!(w.origin(first).await, "directory");

    // Retention runs long after: the events are older than the retention horizon and the held
    // consumer's cursor lies below them.
    sqlx::query(
        "UPDATE events.outbox SET occurred_at = '2026-08-01 00:00:00+00' WHERE type LIKE 'directory.%'",
    )
    .execute(w.t.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO events.consumer (name, last_feed_seq) VALUES ('crm.directory_adopt', 0) \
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
        &["crm.directory_adopt".to_owned()],
    )
    .await
    .unwrap();
    assert_eq!(
        w.count("SELECT count(*) FROM events.outbox WHERE type = 'directory.person.created'")
            .await,
        0,
        "retention trimmed the events"
    );
    assert_eq!(
        w.count("SELECT count(*) FROM events.consumer_gap WHERE consumer = 'crm.directory_adopt'")
            .await,
        1,
        "the loss is recorded"
    );

    // The CRM is enabled: the enable step asks for a reconciliation, the events are gone, and
    // the reconciler adopts every record.
    force_state(&w.t, "crm", PluginState::Enabled).await;
    let report = drain(&w).await;
    assert_eq!(report.handled["crm.directory_adopt"], 0, "{report:?}");
    assert_eq!(w.origin(first).await, "directory");
    let p = &w.t.app.platform;
    wrapt_app::modules::crm::request_directory_adopt(p, p.clock.now())
        .await
        .unwrap();
    assert_eq!(
        w.count("SELECT count(*) FROM jobs.job WHERE kind = 'crm.directory_adopt_reconcile'")
            .await,
        1,
        "the enable step queues a reconciliation"
    );
    let done = wrapt_app::modules::crm::directory_adopt(p)
        .run(&system, 0)
        .await
        .unwrap();
    assert_eq!(done.adopted, 2, "{done:?}");
    assert_eq!(w.origin(first).await, "manual");
    assert_eq!(w.origin(second).await, "meeting");
    for id in [first, second] {
        let sources: Vec<String> =
            sqlx::query_scalar("SELECT unnest(sources) FROM directory.person WHERE id = $1")
                .bind(id)
                .fetch_all(w.t.test.admin())
                .await
                .unwrap();
        assert!(sources.contains(&"crm".to_owned()), "{sources:?}");
        assert_eq!(
            w.count(&format!(
                "SELECT count(*) FROM events.outbox WHERE type = 'crm.person.updated' \
                 AND subject_id = '{id}'"
            ))
            .await,
            1
        );
    }
}
