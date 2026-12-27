//! The world of the R2-shape tests (DR5a, ADR-0126 section 15): a migrated database on which the
//! CRM, as the app wires it (own login role, Directory dual-write), created records before the
//! flip, then `fixtures/r2_shape.sql` was applied in full, then the CRM created records after it.
//! Used by `r1_lifecycle` and `crm_tolerant_reads`. Since DR5b the code under test is release R2's
//! (the Directory registers new people and organizations); records that stand for what release R1
//! creates are put back to graph module `crm` by hand. Needs `WRAPT_TEST_DATABASE_URL`.

use std::future::Future;
use std::sync::Arc;

use serde_json::json;
use uuid::Uuid;
use wrapt_core::principal::{DataClassSet, Principal, PrincipalKind, Role};
use wrapt_core::time::Clock;
use wrapt_core::{Actor, Ctx};
use wrapt_crm_api::{CreateCompany, CreatePerson, CrmService};
use wrapt_testkit::TestDb;

use crate::crm_tx::app_with_crm_login;
use crate::support::login::with_login;
use crate::support::r2_shape;
use crate::support::{self, MAYA, TestApp};

/// The keys of the records of the world, by their story.
pub struct Keys {
    /// Created by the CRM before the flip (graph module `crm`, flipped to `directory` by the
    /// fixture's flip, as every `P`/`C` row is).
    pub pre_co: String,
    pub pre_co2: String,
    pub pre_p: String,
    pub pre_p2: String,
    /// Created after the flip by release R1 (graph module `crm` on a database whose prefixes
    /// belong to `directory`); the world puts the module of these rows back to `crm`, because the
    /// code under test registers them as the Directory's.
    pub post_co: String,
    pub post_co2: String,
    pub post_p: String,
    pub post_p2: String,
    /// Written by R2 and adopted (regular legacy origin, Directory sources include `crm`).
    pub ad_co: String,
    pub ad_p: String,
    /// Written by R2 and not adopted (legacy origin `directory`, Directory sources without `crm`).
    pub un_co: String,
    pub un_p: String,
}

pub struct World {
    pub t: TestApp,
    /// The platform's system context (an admin).
    pub system: Ctx,
    /// Maya, an admin session that reads every data class.
    pub admin: Ctx,
    pub crm: Arc<dyn CrmService>,
    pub keys: Keys,
}

fn body<T: serde::de::DeserializeOwned>(v: serde_json::Value) -> T {
    serde_json::from_value(v).unwrap()
}

/// Creates a company with one domain and one contact (`person`, `email`) through the CRM service,
/// and one more person without an organization. Returns (company, contact person, free person).
async fn records(
    crm: &Arc<dyn CrmService>,
    cx: &Ctx,
    label: &str,
    suffix: &str,
) -> (String, String, String, String) {
    let slug = format!("{label}{suffix}");
    let company: CreateCompany = body(json!({
        "name": format!("{label} Co {suffix}"), "domains": [format!("{slug}.example")]
    }));
    let co = crm.create_company(cx, company).await.unwrap().key;
    let second: CreateCompany = body(json!({
        "name": format!("{label} Second {suffix}"), "domains": [format!("{slug}-second.example")]
    }));
    let co2 = crm.create_company(cx, second).await.unwrap().key;
    let contact = crm
        .add_contact(
            cx,
            &co,
            body(json!({"person": {
                "full_name": format!("{label} Contact {suffix}"),
                "emails": [{"email": format!("contact@{slug}.example"), "primary": true}],
            }})),
        )
        .await
        .unwrap();
    let free: CreatePerson = body(json!({
        "full_name": format!("{label} Free {suffix}"),
        "emails": [{"email": format!("free@{slug}.example"), "primary": true}],
    }));
    let p2 = crm.create_person(cx, free).await.unwrap().key;
    (co, co2, contact.person.key, p2)
}

/// Builds the world and runs `body` with it. The CRM's login role is on for the duration.
pub async fn run<F, Fut>(body: F)
where
    F: FnOnce(World) -> Fut,
    Fut: Future<Output = ()>,
{
    let test = TestDb::new().await.unwrap();
    support::grant_platform_roles(&test).await;
    let admin_options = test.connect_options();
    with_login("crm", &admin_options, || async {
        let t = app_with_crm_login(test).await;
        support::sync_jobs(&t).await;
        support::load_fixture_people(&t).await;
        let system = Ctx::system("r2-shape.tests", t.app.platform.clock.clone());
        // The previous release started on the pre-flip database: its registry is synced then.
        t.app
            .platform
            .graph
            .sync_registry(t.test.db(), &system)
            .await
            .unwrap();
        let clock: Arc<dyn Clock> = t.clock.clone();
        let principal = Principal::new(MAYA, Role::Admin, PrincipalKind::Session)
            .with_auth_time(clock.now())
            .with_data_classes(DataClassSet::ALL);
        let admin = Ctx::builder(Actor::User { user_id: MAYA }, principal, clock)
            .build()
            .unwrap();
        let crm = wrapt_app::modules::crm::service(&t.app.platform);

        let (pre_co, pre_co2, pre_p, pre_p2) = records(&crm, &system, "pre", "one").await;
        r2_shape::full(&t.test).await;
        let (post_co, post_co2, post_p, post_p2) = records(&crm, &system, "post", "one").await;
        // The code under test is release R2's: it registers people and organizations as the
        // Directory's. The "post" records stand for what release R1 creates on this database after
        // a rollback, which stays module `crm` (DR5a): put them back to that owner.
        for key in [&post_co, &post_co2, &post_p, &post_p2] {
            let (prefix, number) = key.split_once('-').unwrap();
            sqlx::query("UPDATE graph.entity SET module = 'crm' WHERE prefix = $1 AND number = $2")
                .bind(prefix)
                .bind(number.parse::<i64>().unwrap())
                .execute(t.test.admin())
                .await
                .unwrap();
        }
        let keys = Keys {
            pre_co,
            pre_co2,
            pre_p,
            pre_p2,
            post_co,
            post_co2,
            post_p,
            post_p2,
            ad_co: r2_shape::key_of(&t.test, r2_shape::ADOPTED_COMPANY).await,
            ad_p: r2_shape::key_of(&t.test, r2_shape::ADOPTED_PERSON).await,
            un_co: r2_shape::key_of(&t.test, r2_shape::UNADOPTED_COMPANY).await,
            un_p: r2_shape::key_of(&t.test, r2_shape::UNADOPTED_PERSON).await,
        };
        body(World {
            t,
            system,
            admin,
            crm,
            keys,
        })
        .await;
    })
    .await;
}

/// The id of the entity `key` (`P-n`, `C-n`).
pub async fn id_of(t: &TestApp, key: &str) -> Uuid {
    let (prefix, number) = key.split_once('-').unwrap();
    sqlx::query_scalar("SELECT id FROM graph.entity WHERE prefix = $1 AND number = $2")
        .bind(prefix)
        .bind(number.parse::<i64>().unwrap())
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

/// `(module, state, title, merged_into)` of an entity's graph row.
pub async fn graph_row(t: &TestApp, key: &str) -> (String, String, String, Option<Uuid>) {
    sqlx::query_as("SELECT module, state, title, merged_into FROM graph.entity WHERE id = $1")
        .bind(id_of(t, key).await)
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

/// A scalar query as the test admin.
pub async fn scalar<T>(t: &TestApp, sql: &str, id: Uuid) -> T
where
    T: for<'r> sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres> + Send + Unpin,
{
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .bind(id)
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}
