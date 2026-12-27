//! A CRM service transaction that runs as the CRM's own login role writes the CRM row, the
//! Directory row, the CRM's graph entity and its outbox event together, and a rolled-back one
//! leaves none of them (ADR-0126 section 2, plan DR3 task 3).

use serde_json::json;
use sqlx::Connection;
use wrapt_app::ProcessRole;
use wrapt_app::config::AppConfig;
use wrapt_core::Ctx;
use wrapt_crm_api::CreatePerson;
use wrapt_db::{Db, DbConfig, PluginPoolConfig, ProcessKind};
use wrapt_testkit::TestDb;

use crate::support::login::{url, with_login};
use crate::support::{self, TestApp};

/// The composed app whose CRM transactions use the CRM's login role.
pub(crate) async fn app_with_crm_login(test: TestDb) -> TestApp {
    let config: AppConfig = support::config(&test, &[]);
    let mut cfg: DbConfig = serde_json::from_value(json!({
        "url": "unused", "max_connections": 12, "acquire_timeout_ms": 10000
    }))
    .unwrap();
    cfg.plugin_pools.insert(
        "crm".to_owned(),
        PluginPoolConfig {
            url: url(&test, "crm"),
            max_connections: 4,
        },
    );
    let db = Db::connect_with(test.connect_options(), &cfg, ProcessKind::Server)
        .await
        .unwrap();
    support::build_on_with_db(test, config, ProcessRole::Server, Vec::new(), db).await
}

fn person(email: &str) -> CreatePerson {
    serde_json::from_value(json!({
        "full_name": "Mara Example",
        "emails": [{"email": email, "primary": true}],
    }))
    .unwrap()
}

async fn count(t: &TestApp, sql: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

/// The four places one created person lands, as counts.
async fn landed(t: &TestApp) -> [i64; 4] {
    [
        count(t, "SELECT count(*) FROM crm.person").await,
        count(t, "SELECT count(*) FROM directory.person").await,
        count(t, "SELECT count(*) FROM graph.entity WHERE prefix = 'P'").await,
        count(
            t,
            "SELECT count(*) FROM events.outbox WHERE type = 'crm.person.created'",
        )
        .await,
    ]
}

#[tokio::test]
async fn directory_writes_from_real_crm_tx() {
    let test = TestDb::new().await.unwrap();
    let admin = test.connect_options();
    with_login("crm", &admin, || async {
        let t = app_with_crm_login(test).await;
        support::sync_jobs(&t).await;
        let cx = Ctx::system("directory.tests", t.app.platform.clock.clone());
        t.app
            .platform
            .graph
            .sync_registry(t.test.db(), &cx)
            .await
            .unwrap();
        let p = &t.app.platform;
        let service = wrapt_app::modules::crm::service(p);
        assert_eq!(landed(&t).await, [0, 0, 0, 0]);

        // A committed create lands in all four places.
        let made = service
            .create_person(&cx, person("mara@kestrel.example"))
            .await
            .unwrap();
        assert_eq!(landed(&t).await, [1, 1, 1, 1]);
        // The CRM's transaction really ran as its own login role.
        let mut conn = sqlx::PgConnection::connect_with(&t.test.connect_options())
            .await
            .unwrap();
        let sessions: i64 =
            sqlx::query_scalar("SELECT count(*) FROM pg_stat_activity WHERE usename = $1")
                .bind(wrapt_db::plugin_role("crm"))
                .fetch_one(&mut conn)
                .await
                .unwrap();
        assert!(sessions >= 1, "the CRM pool connected as its login role");
        let (number, name, owner): (i64, Option<String>, i64) = sqlx::query_as(
            "SELECT d.number, d.display_name, \
                    (SELECT count(*) FROM directory.identifier i WHERE i.entity_id = d.id \
                       AND i.value_norm = 'mara@kestrel.example') \
             FROM directory.person d JOIN crm.person c ON c.id = d.id",
        )
        .fetch_one(t.test.admin())
        .await
        .unwrap();
        assert_eq!(format!("P-{number}"), made.key);
        assert_eq!(name.as_deref(), Some("Mara Example"));
        assert_eq!(owner, 1);
        let source: String = sqlx::query_scalar(
            "SELECT a.source_plugin FROM directory.identifier_assertion a",
        )
        .fetch_one(t.test.admin())
        .await
        .unwrap();
        assert_eq!(source, "crm");

        // A transaction that fails at commit, after every write ran (the mirror write included),
        // leaves none of the four.
        sqlx::raw_sql(
            "CREATE FUNCTION public.dir_test_fail() RETURNS trigger LANGUAGE plpgsql AS \
             $$ BEGIN RAISE EXCEPTION 'forced rollback at commit'; END $$; \
             CREATE CONSTRAINT TRIGGER dir_test_fail AFTER INSERT ON crm.person_email \
             DEFERRABLE INITIALLY DEFERRED FOR EACH ROW \
             WHEN (NEW.email = 'rollback@kestrel.example') EXECUTE FUNCTION public.dir_test_fail()",
        )
        .execute(t.test.admin())
        .await
        .unwrap();
        let failed = service
            .create_person(&cx, person("rollback@kestrel.example"))
            .await;
        assert!(failed.is_err(), "the commit fails");
        assert_eq!(
            landed(&t).await,
            [1, 1, 1, 1],
            "nothing of the rolled-back create remains"
        );
        let gone: i64 = count(
            &t,
            "SELECT (SELECT count(*) FROM directory.identifier WHERE value_norm = 'rollback@kestrel.example') \
                  + (SELECT count(*) FROM crm.person_email WHERE email = 'rollback@kestrel.example')",
        )
        .await;
        assert_eq!(gone, 0);
    })
    .await;
}
