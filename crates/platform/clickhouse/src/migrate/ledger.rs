//! The ledger table `<ledger database>.schema_migrations` (plan D2).

use crate::{ClickHouse, ClickHouseError};

/// One applied migration as the ledger records it.
#[derive(Debug, Clone, PartialEq, Eq, clickhouse::Row, serde::Deserialize)]
pub struct LedgerEntry {
    /// The migration version.
    pub version: u64,
    /// The migration name.
    pub name: String,
    /// SHA-256 (hex) of the file text as written.
    pub checksum: String,
}

/// `CREATE DATABASE IF NOT EXISTS <db>`
pub(crate) fn create_database_sql(database: &str) -> String {
    format!("CREATE DATABASE IF NOT EXISTS {database}")
}

/// The ledger DDL, exactly as ADR-0061 and plan D2 define it.
pub(crate) fn create_table_sql(database: &str) -> String {
    format!(
        "CREATE TABLE IF NOT EXISTS {database}.schema_migrations (\
         version UInt64, name String, checksum FixedString(64), \
         applied_at DateTime64(3, 'UTC') DEFAULT now64(3)) \
         ENGINE = ReplacingMergeTree(applied_at) ORDER BY version"
    )
}

/// Creates the ledger database and table when missing.
pub(crate) async fn ensure(ch: &ClickHouse, database: &str) -> Result<(), ClickHouseError> {
    ch.execute(&create_database_sql(database)).await?;
    ch.execute(&create_table_sql(database)).await
}

/// Reads the ledger (`FINAL`), oldest version first. A missing ledger table reads as empty, so
/// a read-only check of a database that was never migrated does not fail.
pub(crate) async fn read(
    ch: &ClickHouse,
    database: &str,
) -> Result<Vec<LedgerEntry>, ClickHouseError> {
    let exists: u64 = ch
        .call(
            ch.client()
                .query_raw(&format!(
                    "SELECT count() FROM system.tables \
                     WHERE database = '{database}' AND name = 'schema_migrations'"
                ))
                .fetch_one::<u64>(),
        )
        .await?;
    if exists == 0 {
        return Ok(Vec::new());
    }
    ch.call(
        ch.client()
            .query_raw(&format!(
                "SELECT version, name, toString(checksum) AS checksum \
                 FROM {database}.schema_migrations FINAL ORDER BY version"
            ))
            .fetch_all::<LedgerEntry>(),
    )
    .await
}

/// Records one applied migration. `name` and `checksum` are escaped; `name` is a file-name
/// fragment, `checksum` is hex.
pub(crate) async fn record(
    ch: &ClickHouse,
    database: &str,
    version: u64,
    name: &str,
    checksum: &str,
) -> Result<(), ClickHouseError> {
    let name = name.replace('\\', "\\\\").replace('\'', "\\'");
    ch.execute(&format!(
        "INSERT INTO {database}.schema_migrations (version, name, checksum) \
         VALUES ({version}, '{name}', '{checksum}')"
    ))
    .await
}
