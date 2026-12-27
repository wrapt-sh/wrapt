//! Template databases: built once per plan under an advisory lock, cloned per test (plan D8).

use std::collections::BTreeSet;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use sqlx::{AssertSqlSafe, Connection, PgConnection, query_scalar, raw_sql};
use tokio::time::Instant;
use wrapt_db::migrate::{MigrationPlan, run_all};

use crate::TestKitError;
use crate::url::ServerUrl;

/// The first key of the session advisory lock taken on the maintenance database while a template
/// is checked or built. The second key is derived from the plan ([`lock_key_2`]), so only callers
/// of the same plan queue behind each other and different templates build side by side.
const LOCK_KEY_1: i32 = 0x4841_5253; // "HARS"

/// The second lock key of `plan`: the first 8 hex characters of its hash, as an `i32`.
fn lock_key_2(plan: &MigrationPlan) -> i32 {
    let first = plan.hash().chars().take(8).collect::<String>();
    let bits = u32::from_str_radix(&first, 16).unwrap_or(0);
    i32::from_ne_bytes(bits.to_ne_bytes())
}

/// How long a caller waits for another process that is building a template.
const LOCK_WAIT: Duration = Duration::from_secs(600);

/// Templates this process has ensured (key: server URL without password plus template name).
fn ensured() -> &'static Mutex<BTreeSet<String>> {
    static ENSURED: OnceLock<Mutex<BTreeSet<String>>> = OnceLock::new();
    ENSURED.get_or_init(|| Mutex::new(BTreeSet::new()))
}

fn cache_key(server: &ServerUrl, name: &str) -> String {
    format!("{}#{name}", server.display_url(""))
}

fn remember(server: &ServerUrl, name: &str, present: bool) {
    let mut set = ensured()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if present {
        set.insert(cache_key(server, name));
    } else {
        set.remove(&cache_key(server, name));
    }
}

fn is_remembered(server: &ServerUrl, name: &str) -> bool {
    ensured()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .contains(&cache_key(server, name))
}

/// The name of the template database for `plan`: `wrapt_tpl_<16 hex>`.
pub(crate) fn template_name(plan: &MigrationPlan) -> String {
    format!("wrapt_tpl_{}", plan.hash())
}

pub(crate) async fn exec(
    conn: &mut PgConnection,
    sql: String,
    step: &str,
) -> Result<(), TestKitError> {
    raw_sql(AssertSqlSafe(sql))
        .execute(&mut *conn)
        .await
        .map(|_| ())
        .map_err(TestKitError::database(step))
}

/// Makes sure the template for `plan` exists, complete and marked. Returns its name and whether
/// this call built it.
pub(crate) async fn ensure(
    server: &ServerUrl,
    plan: &MigrationPlan,
) -> Result<(String, bool), TestKitError> {
    let name = template_name(plan);
    if is_remembered(server, &name) {
        return Ok((name, false));
    }
    let mut maintenance = PgConnection::connect_with(&server.options())
        .await
        .map_err(TestKitError::database(
            "connecting to the maintenance database",
        ))?;
    let outcome = ensure_locked(&mut maintenance, server, plan, &name).await;
    // Closing the session releases the advisory lock; best effort.
    let _ = maintenance.close().await;
    let built = outcome?;
    remember(server, &name, true);
    Ok((name, built))
}

/// Takes the build lock `(LOCK_KEY_1, key2)` on `conn`, waiting up to `wait`. Held until the
/// session ends.
async fn take_build_lock(
    maintenance: &mut PgConnection,
    key2: i32,
    wait: Duration,
) -> Result<(), TestKitError> {
    // Poll with `pg_try_advisory_lock` rather than blocking in `pg_advisory_lock`: a statement
    // blocked on the lock holds a virtual transaction, and the builder's `CREATE INDEX
    // CONCURRENTLY` waits for every such transaction (see wrapt-db's `run_all`).
    let started = Instant::now();
    let mut delay = Duration::from_millis(20);
    loop {
        let acquired: bool = query_scalar("SELECT pg_try_advisory_lock($1::int4, $2::int4)")
            .bind(LOCK_KEY_1)
            .bind(key2)
            .fetch_one(&mut *maintenance)
            .await
            .map_err(TestKitError::database("taking the template build lock"))?;
        if acquired {
            break;
        }
        if started.elapsed() > wait {
            return Err(TestKitError::LockTimeout {
                seconds: wait.as_secs(),
            });
        }
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(Duration::from_millis(250));
    }
    Ok(())
}

async fn ensure_locked(
    maintenance: &mut PgConnection,
    server: &ServerUrl,
    plan: &MigrationPlan,
    name: &str,
) -> Result<bool, TestKitError> {
    take_build_lock(maintenance, lock_key_2(plan), LOCK_WAIT).await?;

    let marked: Option<bool> =
        query_scalar("SELECT datistemplate FROM pg_database WHERE datname = $1")
            .bind(name)
            .fetch_optional(&mut *maintenance)
            .await
            .map_err(TestKitError::database("looking for the template"))?;
    match marked {
        Some(true) => return Ok(false),
        // A crashed build left it unmarked: rebuild from scratch.
        Some(false) => {
            exec(
                maintenance,
                format!("DROP DATABASE \"{name}\" WITH (FORCE)"),
                "dropping an unfinished template",
            )
            .await?;
        }
        None => {}
    }

    exec(
        maintenance,
        format!("CREATE DATABASE \"{name}\""),
        "creating the template",
    )
    .await?;
    if let Err(e) = migrate_template(server, plan, name).await {
        // Do not leave an unmarked database behind; the next call would rebuild it anyway.
        let _ = exec(
            maintenance,
            format!("DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"),
            "dropping the failed template",
        )
        .await;
        return Err(e);
    }
    // The completion marker: only a marked template is reused.
    exec(
        maintenance,
        format!("ALTER DATABASE \"{name}\" WITH IS_TEMPLATE true ALLOW_CONNECTIONS false"),
        "marking the template",
    )
    .await?;
    Ok(true)
}

async fn migrate_template(
    server: &ServerUrl,
    plan: &MigrationPlan,
    name: &str,
) -> Result<(), TestKitError> {
    let mut conn = PgConnection::connect_with(&server.options_for(name))
        .await
        .map_err(TestKitError::database("connecting to the template"))?;
    let report = run_all(&mut conn, plan).await;
    let _ = conn.close().await;
    report?;
    Ok(())
}

/// Creates `target` as a copy of `template`.
pub(crate) async fn clone_database(
    server: &ServerUrl,
    template: &str,
    target: &str,
) -> Result<(), TestKitError> {
    let mut conn = PgConnection::connect_with(&server.options())
        .await
        .map_err(TestKitError::database(
            "connecting to the maintenance database",
        ))?;
    let created = exec(
        &mut conn,
        format!("CREATE DATABASE \"{target}\" TEMPLATE \"{template}\" STRATEGY = FILE_COPY"),
        &format!("cloning {template} into {target}"),
    )
    .await;
    let _ = conn.close().await;
    created
}

/// Removes the template of `plan` (tests clean up after plans that are unique to them).
/// PostgreSQL refuses to drop a template database, so the marker comes off first.
pub(crate) async fn drop_template(
    server: &ServerUrl,
    plan: &MigrationPlan,
) -> Result<(), TestKitError> {
    let name = template_name(plan);
    let mut conn = PgConnection::connect_with(&server.options())
        .await
        .map_err(TestKitError::database(
            "connecting to the maintenance database",
        ))?;
    let result = async {
        let exists: bool =
            query_scalar("SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1)")
                .bind(&name)
                .fetch_one(&mut conn)
                .await
                .map_err(TestKitError::database("looking for the template"))?;
        if exists {
            exec(
                &mut conn,
                format!("ALTER DATABASE \"{name}\" WITH IS_TEMPLATE false"),
                "unmarking the template",
            )
            .await?;
            exec(
                &mut conn,
                format!("DROP DATABASE \"{name}\" WITH (FORCE)"),
                "dropping the template",
            )
            .await?;
        }
        Ok(())
    }
    .await;
    let _ = conn.close().await;
    remember(server, &name, false);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::url::TestEnv;
    use wrapt_db::Schema;
    use wrapt_db::migrate::{MigrationOrder, MigratorSpec};

    fn plan_with(marker: &str) -> MigrationPlan {
        let order = MigrationOrder::from_toml(
            "[[migrator]]\nschema = \"fx_tpllock\"\ncrate = \"wrapt-fixture-tpllock\"\npath = \"p\"\n",
        )
        .unwrap();
        let sql = format!("SELECT 1; -- {marker}");
        let spec = MigratorSpec::from_migrations(
            Schema::new("fx_tpllock"),
            "wrapt-fixture-tpllock",
            &[(1, &sql)],
        );
        MigrationPlan::new(&order, [spec]).unwrap()
    }

    #[test]
    fn the_lock_key_follows_the_plan_hash() {
        let (a, b) = (plan_with("a"), plan_with("b"));
        assert_eq!(lock_key_2(&a), lock_key_2(&plan_with("a")));
        assert_ne!(lock_key_2(&a), lock_key_2(&b));
        let first = u32::from_str_radix(&a.hash()[..8], 16).unwrap();
        assert_eq!(lock_key_2(&a).to_ne_bytes(), first.to_ne_bytes());
    }

    #[tokio::test]
    async fn builds_of_different_plans_do_not_wait_for_each_other() {
        let server = ServerUrl::resolve(&TestEnv::from_process()).unwrap();
        let run = uuid::Uuid::now_v7();
        let (a, b) = (
            plan_with(&format!("{run} a")),
            plan_with(&format!("{run} b")),
        );
        let mut one = PgConnection::connect_with(&server.options()).await.unwrap();
        let mut two = PgConnection::connect_with(&server.options()).await.unwrap();
        let mut three = PgConnection::connect_with(&server.options()).await.unwrap();

        take_build_lock(&mut one, lock_key_2(&a), Duration::from_secs(5))
            .await
            .unwrap();
        // A different plan gets its lock at once ...
        take_build_lock(&mut two, lock_key_2(&b), Duration::from_millis(200))
            .await
            .unwrap();
        // ... the same plan has to wait.
        let blocked = take_build_lock(&mut three, lock_key_2(&a), Duration::from_millis(200)).await;
        assert!(
            matches!(blocked, Err(TestKitError::LockTimeout { .. })),
            "{blocked:?}"
        );
    }
}
