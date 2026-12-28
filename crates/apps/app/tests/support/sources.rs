//! The creation sources of the Directory (ADR-0126 section 6) in the composed app: an
//! administrator switches them through the API, and what they made is read from the tables.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_http::HttpApp;

use super::integrations::{Session, session};
use super::{APP_ORIGIN, MAYA, TestApp, body_json, http_app, send};

/// Lets the Directory serve: the CRM's copy is complete and a full drift run found nothing.
pub async fn serve(t: &TestApp) {
    let p = &t.app.platform;
    let cx = Ctx::system("sources.tests", p.clock.clone());
    let job = wrapt_app::modules::crm::directory_backfill(p);
    assert!(job.run(&cx, 7, || false).await.unwrap().done);
    let drift = wrapt_app::modules::directory::drift_checker(p);
    let report = drift
        .check(&cx, wrapt_directory::DriftMode::Full)
        .await
        .unwrap();
    assert_eq!(report.drift, 0);
    assert!(wrapt_app::modules::directory::gate(p).serves(&cx).await);
}

/// Maya, an administrator, at the settings of the creation sources.
pub struct Admin {
    app: HttpApp,
    maya: Session,
}

impl Admin {
    pub async fn new(t: &TestApp) -> Self {
        let app = http_app(t);
        let maya = session(t, &app, MAYA).await;
        Self { app, maya }
    }

    pub async fn call(
        &self,
        verb: &str,
        uri: &str,
        body: Option<Value>,
        if_match: Option<i64>,
    ) -> (u16, Value) {
        let mut b = axum::http::Request::builder()
            .method(verb)
            .uri(uri)
            .header("cookie", &self.maya.cookie)
            .header("content-type", "application/json");
        if verb != "GET" {
            b = b
                .header("origin", APP_ORIGIN)
                .header("x-csrf-token", &self.maya.csrf)
                .header("idempotency-key", Uuid::now_v7().to_string());
        }
        if let Some(version) = if_match {
            b = b.header("if-match", format!("\"{version}\""));
        }
        let body = body.map_or_else(axum::body::Body::empty, |b| b.to_string().into());
        let res = send(&self.app, b.body(body).unwrap(), None).await;
        (res.status().as_u16(), body_json(res).await)
    }

    /// The source `id` as the settings show it.
    pub async fn source(&self, id: &str) -> Value {
        let (status, list) = self
            .call("GET", "/api/v1/directory/sources", None, None)
            .await;
        assert_eq!(status, 200, "{list}");
        let sources = list["items"].as_array().unwrap();
        let found = sources.iter().find(|s| s["id"] == id);
        found.unwrap_or_else(|| panic!("{id} in {list}")).clone()
    }

    /// Switches `id` on or off, confirming the statement the settings show.
    pub async fn switch(&self, id: &str, on: bool) {
        let shown = self.source(id).await;
        let (status, source) = self
            .call(
                "PATCH",
                &format!("/api/v1/directory/sources/{id}"),
                Some(json!({"enabled": on, "statement_version": shown["statement_version"]})),
                shown["version"].as_i64(),
            )
            .await;
        assert_eq!(status, 200, "{source}");
        assert_eq!(source["enabled"], on);
    }

    /// Counts the earlier records of `id`.
    pub async fn preview(&self, id: &str) -> Value {
        let uri = format!("/api/v1/directory/sources/{id}:previewBackfill");
        let (status, preview) = self.call("POST", &uri, None, None).await;
        assert_eq!(status, 200, "{preview}");
        preview
    }

    /// Starts the back-fill of `preview`; returns its id.
    pub async fn start(&self, id: &str, preview: &Value) -> String {
        let uri = format!("/api/v1/directory/sources/{id}:backfill");
        let body = json!({"preview_token": preview["preview_token"]});
        let (status, run) = self.call("POST", &uri, Some(body), None).await;
        assert_eq!(status, 202, "{run}");
        run["id"].as_str().unwrap().to_owned()
    }

    /// The back-fill `id`.
    pub async fn run(&self, id: &str) -> Value {
        let uri = format!("/api/v1/directory/backfills/{id}");
        let (status, run) = self.call("GET", &uri, None, None).await;
        assert_eq!(status, 200, "{run}");
        run
    }
}

/// Runs `jobs`, among them a back-fill that was started, and makes `change` after the back-fill
/// read its list and before it creates the first record: the list is read without the lock on the
/// plugins, and each record waits for it.
pub fn after_the_list<'a>(
    t: &'a TestApp,
    jobs: impl Future<Output = ()> + 'a,
    change: impl Future<Output = ()> + 'a,
) -> std::pin::Pin<Box<dyn Future<Output = ()> + 'a>> {
    Box::pin(async move {
        let mut plugins = t.test.admin().begin().await.unwrap();
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext('plugins.install'))")
            .execute(&mut *plugins)
            .await
            .unwrap();
        let meanwhile = async {
            for _ in 0..200 {
                let waits: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE locktype = 'advisory' \
                   AND NOT granted AND database = \
                     (SELECT oid FROM pg_database WHERE datname = current_database()))",
                )
                .fetch_one(t.test.admin())
                .await
                .unwrap();
                if waits {
                    change.await;
                    plugins.rollback().await.unwrap();
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            panic!("no record waited");
        };
        tokio::join!(jobs, meanwhile);
    })
}

/// The five counts of a preview or a run, in the order created, erased, known, excluded and (for
/// a preview) outside retention.
pub fn counts(shown: &Value) -> Vec<i64> {
    let created = if shown["eligible"].is_null() {
        "created"
    } else {
        "eligible"
    };
    [created, "erased", "known", "excluded", "outside_retention"]
        .iter()
        .filter_map(|name| shown[*name].as_i64())
        .collect()
}

/// A record a creation source made: its address or domain, name, source, sources and data class,
/// and what the assertion of the address keeps.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct Made {
    pub value: String,
    pub name: String,
    pub creation_source: String,
    pub sources: Vec<String>,
    pub data_class: Option<String>,
    pub evidence: Value,
}

/// Every record made by a creation source, by address.
pub async fn made(t: &TestApp) -> Vec<Made> {
    let one = |table: &str, name: &str| {
        format!(
            "SELECT i.value_norm AS value, r.{name} AS name, r.creation_source, r.sources, \
                    r.data_class, a.evidence \
             FROM directory.{table} r \
             JOIN directory.identifier i ON i.entity_id = r.id AND i.valid_to IS NULL \
                  AND i.kind IN ('email', 'domain') \
             JOIN directory.identifier_assertion a ON a.identifier_id = i.id AND a.valid_to IS NULL \
             WHERE r.creation_source IS NOT NULL"
        )
    };
    let sql = format!(
        "{} UNION ALL {} ORDER BY 1",
        one("person", "display_name"),
        one("organization", "name")
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .fetch_all(t.test.admin())
        .await
        .unwrap()
}

/// The addresses and domains of [`made`].
pub async fn made_of(t: &TestApp) -> Vec<String> {
    made(t).await.into_iter().map(|m| m.value).collect()
}

/// What the plugins say about the address: each with whether it still says so, and the addresses
/// of the CRM's own rows. Empty when nothing is left of it.
pub async fn told(t: &TestApp, email: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT a.source_plugin || CASE WHEN a.valid_to IS NULL THEN '' ELSE ' (ended)' END \
         FROM directory.identifier i \
         LEFT JOIN directory.identifier_assertion a ON a.identifier_id = i.id \
         WHERE i.value_norm = $1 \
         UNION ALL SELECT 'row of the CRM' FROM crm.person_email WHERE email = $1 ORDER BY 1",
    )
    .bind(email)
    .fetch_all(t.test.admin())
    .await
    .unwrap()
}

/// The sources of the person called `name`.
pub async fn sources_of(t: &TestApp, name: &str) -> Vec<String> {
    sqlx::query_scalar("SELECT sources FROM directory.person WHERE display_name = $1")
        .bind(name)
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

/// Lets the CRM create the person `name` with the address, whoever made it before.
pub async fn crm_creates(t: &TestApp, name: &str, email: &str) {
    let cx = Ctx::system("sources.tests", t.app.platform.clock.clone());
    let body = json!({"full_name": name, "emails": [{"email": email}]});
    wrapt_app::modules::crm::service(&t.app.platform)
        .create_person(&cx, serde_json::from_value(body).unwrap())
        .await
        .unwrap();
}

/// Places a legal hold on `reference`.
pub async fn hold(admin: &Admin, reference: &str) {
    let body = json!({"ref": reference, "reason": "Dispute pending"});
    let uri = "/api/v1/admin/privacy/legal-holds";
    let (status, held) = admin.call("POST", uri, Some(body), None).await;
    assert_eq!(status, 200, "{held}");
}

/// How many people and organizations the Directory and the CRM hold.
pub async fn held(t: &TestApp) -> (i64, i64, i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM directory.person), \
                (SELECT count(*) FROM directory.organization), \
                (SELECT count(*) FROM crm.person), (SELECT count(*) FROM crm.company)",
    )
    .fetch_one(t.test.admin())
    .await
    .unwrap()
}

/// Keeps the projects apart from now on.
pub async fn isolate(t: &TestApp) {
    let p = &t.app.platform;
    p.settings
        .write_guarded(
            &Ctx::system("sources.tests", p.clock.clone()),
            wrapt_settings::GuardedWrite::for_key("projects.isolation").unwrap(),
            json!(true),
        )
        .await
        .unwrap();
    p.identity.evict_cached_all();
}
