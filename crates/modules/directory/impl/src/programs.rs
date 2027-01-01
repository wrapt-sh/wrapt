//! What a plugin that is a program of its own may do here. Wrapt writes it when it installs,
//! updates and purges the plugin.

use serde_json::json;
use sqlx::PgConnection;
use wrapt_plugin_sdk::directory::DIRECTORY;
use wrapt_plugin_sdk::manifest::Manifest;

/// The plugin that keeps the Directory's own records.
const CRM: &str = "crm";

/// Lets `role`, the plugin's role in the database, call the functions for other plugins, and
/// records the identifier kinds and fields of its manifest. Replaces what was there: a plugin that
/// does not name the Directory as a dependency gets nothing. `conn` acts as the migrator.
///
/// # Errors
/// A database failure, also when a declared data class does not belong to Wrapt or to the plugin.
pub async fn admit_program(
    conn: &mut PgConnection,
    manifest: &Manifest,
    role: &str,
) -> Result<(), sqlx::Error> {
    let plugin = manifest.plugin.id.as_str();
    dismiss_program(conn, plugin, role).await?;
    let needs = &manifest.dependencies;
    if !needs.requires.contains_key(DIRECTORY) && !needs.optional.contains_key(DIRECTORY) {
        return Ok(());
    }
    sqlx::query("SELECT directory_api_v1._admit($1, $2)")
        .bind(role)
        .bind(plugin == CRM)
        .execute(&mut *conn)
        .await?;
    let adds = &manifest.provides.directory;
    let kinds = adds.identifier_kinds.iter().map(
        |k| json!({"what": "identifier", "name": k.kind, "entity": k.entity, "data_class": k.data_class}),
    );
    let fields = adds.attributes.iter().map(
        |a| json!({"what": "field", "name": a.key, "entity": a.entity, "data_class": a.data_class}),
    );
    declare(conn, plugin, kinds.chain(fields).collect()).await
}

/// Takes the rights of `role` away and forgets what its plugin declared. `conn` acts as the
/// migrator. Safe to repeat, also when the role is gone.
///
/// # Errors
/// A database failure.
pub async fn dismiss_program(
    conn: &mut PgConnection,
    plugin: &str,
    role: &str,
) -> Result<(), sqlx::Error> {
    declare(conn, plugin, Vec::new()).await?;
    let there = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = $1)");
    if !there.bind(role).fetch_one(&mut *conn).await? {
        return Ok(());
    }
    let role = role.replace('"', "\"\"");
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "REVOKE ALL ON ALL FUNCTIONS IN SCHEMA directory_api_v1 FROM \"{role}\"; \
         REVOKE ALL ON SCHEMA directory_api_v1 FROM \"{role}\""
    )))
    .execute(conn)
    .await
    .map(drop)
}

async fn declare(
    conn: &mut PgConnection,
    plugin: &str,
    declared: Vec<serde_json::Value>,
) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT directory_api_v1._declare($1, $2)")
        .bind(plugin)
        .bind(serde_json::Value::from(declared))
        .execute(conn)
        .await
        .map(drop)
}
