//! Whether ClickHouse has finished every write of a writer (plan D0).

use crate::{ClickHouse, ClickHouseError};

/// Whether ClickHouse has finished every write whose query id starts with `prefix` (no database
/// transaction may be open): kills the queries of the prefix, then `false` while any still runs,
/// flushes the async insert queue, then `false` while an entry of the prefix is left.
///
/// The prefix is inlined into SQL, so it must be non-empty and only `[a-z0-9-]`.
///
/// # Errors
/// [`ClickHouseError::Config`] for a prefix that is not plain; otherwise the server's error. The
/// caller keeps its claim.
pub async fn settled(ch: &ClickHouse, prefix: &str) -> Result<bool, ClickHouseError> {
    if prefix.is_empty()
        || !prefix
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(ClickHouseError::Config(
            "a query id prefix is non-empty and only [a-z0-9-]".to_owned(),
        ));
    }
    exec(
        ch,
        &format!("KILL QUERY WHERE startsWith(query_id, '{prefix}') ASYNC"),
    )
    .await?;
    let running = count(
        ch,
        &format!("SELECT count() FROM system.processes WHERE startsWith(query_id, '{prefix}')"),
    )
    .await?;
    if running > 0 {
        return Ok(false);
    }
    exec(ch, "SYSTEM FLUSH ASYNC INSERT QUEUE").await?;
    let queued = count(
        ch,
        &format!(
            "SELECT count() FROM system.asynchronous_inserts
             WHERE arrayExists(q -> startsWith(q, '{prefix}'), entries.query_id)"
        ),
    )
    .await?;
    Ok(queued == 0)
}

async fn exec(ch: &ClickHouse, sql: &str) -> Result<(), ClickHouseError> {
    ch.client()
        .query_raw(sql)
        .execute()
        .await
        .map_err(|e| ch.map_error(&e))
}

async fn count(ch: &ClickHouse, sql: &str) -> Result<u64, ClickHouseError> {
    ch.client()
        .query_raw(sql)
        .fetch_one::<u64>()
        .await
        .map_err(|e| ch.map_error(&e))
}
