//! `threads.cloud_server` reads and writes (OV4d, plan D3). Every function takes the caller's
//! transaction; the state changes name the states they may start from, so a row that moved on
//! meanwhile (a destroy, another run of the job) is left alone.

use std::collections::HashMap;

use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_db::Tx;
use wrapt_threads_api::{RunnerServerRef, ServerProvider, ServerState};

use crate::service::Failure;

/// One `threads.cloud_server` row.
#[derive(Debug, Clone)]
pub(crate) struct ServerRow {
    pub(crate) id: Uuid,
    pub(crate) provider: String,
    pub(crate) name: String,
    pub(crate) region: String,
    pub(crate) size: String,
    pub(crate) price_hourly: Option<f64>,
    pub(crate) state: String,
    pub(crate) provider_ref: Option<String>,
    pub(crate) public_ipv4: Option<String>,
    pub(crate) error: Option<String>,
    pub(crate) connection_id: Option<Uuid>,
    pub(crate) connection_scope: Option<String>,
    pub(crate) token_id: Option<Uuid>,
    pub(crate) tag: String,
    pub(crate) created_by: Option<Uuid>,
    pub(crate) created_at: Timestamp,
    pub(crate) destroy_requested_by: Option<Uuid>,
    pub(crate) destroyed_by: Option<Uuid>,
    pub(crate) destroyed_at: Option<Timestamp>,
    pub(crate) last_checked_at: Option<Timestamp>,
    /// The one port a server created for a Wrapt-dials join opens in its firewall (OV4d2).
    pub(crate) firewall_port: Option<u16>,
    /// The provider's firewall id, once it exists (OV4d2).
    pub(crate) firewall_ref: Option<String>,
    pub(crate) burst: bool,
    pub(crate) last_busy_at: Option<Timestamp>,
    pub(crate) billing_ended_at: Option<Timestamp>,
}

pub(crate) const COLUMNS: &str = "id, provider, name, region, size, price_hourly, state, \
    provider_ref, public_ipv4, error, connection_id, connection_scope, token_id, tag, created_by, \
    created_at, destroy_requested_by, destroyed_by, destroyed_at, last_checked_at, firewall_port, \
    firewall_ref, burst, last_busy_at, billing_ended_at";

impl ServerRow {
    fn from_row(r: &sqlx::postgres::PgRow) -> Result<Self, Failure> {
        Ok(Self {
            id: r.try_get("id")?,
            provider: r.try_get("provider")?,
            name: r.try_get("name")?,
            region: r.try_get("region")?,
            size: r.try_get("size")?,
            price_hourly: r.try_get("price_hourly")?,
            state: r.try_get("state")?,
            provider_ref: r.try_get("provider_ref")?,
            public_ipv4: r.try_get("public_ipv4")?,
            error: r.try_get("error")?,
            connection_id: r.try_get("connection_id")?,
            connection_scope: r.try_get("connection_scope")?,
            token_id: r.try_get("token_id")?,
            tag: r.try_get("tag")?,
            created_by: r.try_get("created_by")?,
            created_at: r.try_get("created_at")?,
            destroy_requested_by: r.try_get("destroy_requested_by")?,
            destroyed_by: r.try_get("destroyed_by")?,
            destroyed_at: r.try_get("destroyed_at")?,
            last_checked_at: r.try_get("last_checked_at")?,
            firewall_port: r
                .try_get::<Option<i32>, _>("firewall_port")?
                .and_then(|p| u16::try_from(p).ok()),
            firewall_ref: r.try_get("firewall_ref")?,
            burst: r.try_get("burst")?,
            last_busy_at: r.try_get("last_busy_at")?,
            billing_ended_at: r.try_get("billing_ended_at")?,
        })
    }

    pub(crate) fn provider(&self) -> Option<ServerProvider> {
        ServerProvider::parse(&self.provider)
    }

    pub(crate) fn state(&self) -> Option<ServerState> {
        ServerState::parse(&self.state)
    }
}

/// What a new server row is made from.
#[derive(Debug, Clone)]
pub(crate) struct NewRow {
    pub(crate) id: Uuid,
    pub(crate) provider: ServerProvider,
    pub(crate) name: String,
    pub(crate) region: String,
    pub(crate) size: String,
    pub(crate) price_hourly: Option<f64>,
    pub(crate) connection_id: Option<Uuid>,
    pub(crate) connection_scope: Option<String>,
    pub(crate) token_id: Uuid,
    pub(crate) tag: String,
    pub(crate) by: Uuid,
    /// The port a Wrapt-dials server's firewall opens; `None` for every other server.
    pub(crate) firewall_port: Option<u16>,
    pub(crate) burst: bool,
}

/// Inserts a `requested` row. The unique index on live names turns a racing duplicate into a
/// conflict.
pub(crate) async fn insert(tx: &mut Tx, new: &NewRow, now: Timestamp) -> Result<(), Failure> {
    sqlx::query(
        "INSERT INTO threads.cloud_server
            (id, provider, name, region, size, price_hourly, state, connection_id,
             connection_scope, token_id, tag, created_by, created_at, updated_at, firewall_port,
             burst)
         VALUES ($1, $2, $3, $4, $5, $6, 'requested', $7, $8, $9, $10, $11, $12, $12, $13, $14)",
    )
    .bind(new.id)
    .bind(new.provider.as_str())
    .bind(&new.name)
    .bind(&new.region)
    .bind(&new.size)
    .bind(new.price_hourly)
    .bind(new.connection_id)
    .bind(&new.connection_scope)
    .bind(new.token_id)
    .bind(&new.tag)
    .bind(new.by)
    .bind(now)
    .bind(new.firewall_port.map(i32::from))
    .bind(new.burst)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// One server by id; `lock` takes the row lock.
pub(crate) async fn get(tx: &mut Tx, id: Uuid, lock: bool) -> Result<Option<ServerRow>, Failure> {
    let q = format!(
        "SELECT {COLUMNS} FROM threads.cloud_server WHERE id = $1{}",
        if lock { " FOR UPDATE" } else { "" }
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(q))
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
    row.as_ref().map(ServerRow::from_row).transpose()
}

/// How many servers the list shows besides the ones not destroyed or released.
pub(crate) const LIST_RECENT: i64 = 50;

/// The servers not destroyed or released first, then the most recent others.
pub(crate) async fn list(tx: &mut Tx) -> Result<Vec<ServerRow>, Failure> {
    let q = format!(
        "(SELECT {COLUMNS} FROM threads.cloud_server
           WHERE state NOT IN ('destroyed', 'released') ORDER BY created_at DESC, id DESC)
         UNION ALL
         (SELECT {COLUMNS} FROM threads.cloud_server
           WHERE state IN ('destroyed', 'released') ORDER BY created_at DESC, id DESC LIMIT {LIST_RECENT})"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(q))
        .fetch_all(&mut **tx)
        .await?;
    rows.iter().map(ServerRow::from_row).collect()
}

/// The rows the reconcile job looks at: servers that are not finished (`requested`, `creating`,
/// `running` and `destroying`), oldest first. A `destroying` row exists only because its
/// requester passed the connection's ownership check (`may_use`) before anything was written, so
/// the job retries the delete for it with the row's own connection.
pub(crate) async fn open(tx: &mut Tx) -> Result<Vec<ServerRow>, Failure> {
    let q = format!(
        "SELECT {COLUMNS} FROM threads.cloud_server
         WHERE state IN ('requested', 'creating', 'running', 'destroying')
         ORDER BY created_at, id"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(q))
        .fetch_all(&mut **tx)
        .await?;
    rows.iter().map(ServerRow::from_row).collect()
}

/// Whether a live cloud server holds `name`, other than the one whose token is `own_token`.
pub(crate) async fn reserved(
    tx: &mut Tx,
    name: &str,
    own_token: Option<Uuid>,
) -> Result<bool, Failure> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM threads.cloud_server
             WHERE name = $1 AND state IN ('requested', 'creating', 'running')
               AND token_id IS DISTINCT FROM $2)",
    )
    .bind(name)
    .bind(own_token)
    .fetch_one(&mut **tx)
    .await?)
}

/// What to write when a server moves to a new state.
#[derive(Debug, Clone, Default)]
pub(crate) struct Move<'a> {
    pub(crate) provider_ref: Option<&'a str>,
    pub(crate) public_ipv4: Option<&'a str>,
    /// `Some("")` clears the error.
    pub(crate) error: Option<&'a str>,
    /// Marks the time of the last look at the provider.
    pub(crate) checked: bool,
    /// When the provider's resource stopped existing (never overwritten once set).
    pub(crate) billing_ended: Option<Timestamp>,
}

/// Moves the server to `to` when it is in one of `from`. Returns whether it moved.
pub(crate) async fn set_state(
    tx: &mut Tx,
    id: Uuid,
    from: &[&str],
    to: &str,
    mv: &Move<'_>,
    now: Timestamp,
) -> Result<bool, Failure> {
    let from: Vec<String> = from.iter().map(|s| (*s).to_owned()).collect();
    let done = sqlx::query(
        "UPDATE threads.cloud_server SET
            state = $3,
            provider_ref = COALESCE($4, provider_ref),
            public_ipv4 = COALESCE($5, public_ipv4),
            error = CASE WHEN $6::text IS NULL THEN error WHEN $6 = '' THEN NULL ELSE $6 END,
            last_checked_at = CASE WHEN $7 THEN $8 ELSE last_checked_at END,
            billing_ended_at = COALESCE(billing_ended_at, $9),
            updated_at = $8
         WHERE id = $1 AND state = ANY($2)",
    )
    .bind(id)
    .bind(&from)
    .bind(to)
    .bind(mv.provider_ref)
    .bind(mv.public_ipv4)
    .bind(mv.error)
    .bind(mv.checked)
    .bind(now)
    .bind(mv.billing_ended)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    Ok(done > 0)
}

/// Records what the provider said about a server without changing its state.
pub(crate) async fn note(
    tx: &mut Tx,
    id: Uuid,
    mv: &Move<'_>,
    now: Timestamp,
) -> Result<(), Failure> {
    sqlx::query(
        "UPDATE threads.cloud_server SET
            public_ipv4 = COALESCE($2, public_ipv4),
            error = CASE WHEN $3::text IS NULL THEN error WHEN $3 = '' THEN NULL ELSE $3 END,
            last_checked_at = CASE WHEN $4 THEN $5 ELSE last_checked_at END,
            updated_at = $5
         WHERE id = $1",
    )
    .bind(id)
    .bind(mv.public_ipv4)
    .bind(mv.error)
    .bind(mv.checked)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Spends a pairing token (`used_at` set) so it can never be claimed. An already used token is
/// left as it is.
pub(crate) async fn spend_token(tx: &mut Tx, token: Uuid, now: Timestamp) -> Result<(), Failure> {
    sqlx::query(
        "UPDATE threads.runner_pairing_token SET used_at = COALESCE(used_at, $2) WHERE id = $1",
    )
    .bind(token)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Whether a token is expired and was never used.
pub(crate) async fn token_lapsed(
    tx: &mut Tx,
    token: Uuid,
    now: Timestamp,
) -> Result<bool, Failure> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM threads.runner_pairing_token
             WHERE id = $1 AND used_at IS NULL AND expires_at <= $2)",
    )
    .bind(token)
    .bind(now)
    .fetch_one(&mut **tx)
    .await?)
}

/// The pairing the server's token produced: its profile, state and key fingerprint.
pub(crate) async fn pairing_of(
    tx: &mut Tx,
    token: Uuid,
) -> Result<Option<(String, String, String)>, Failure> {
    Ok(sqlx::query_as(
        "SELECT p.profile, p.state, p.fingerprint
         FROM threads.runner_pairing_token t
         JOIN threads.runner_pairing p ON p.id = t.pairing_id WHERE t.id = $1",
    )
    .bind(token)
    .fetch_optional(&mut **tx)
    .await?)
}

/// The server each profile runs on, for the admin runner list: the newest server that has the
/// profile as a member, never a failed one.
pub(crate) async fn refs(tx: &mut Tx) -> Result<HashMap<String, RunnerServerRef>, Failure> {
    refs_of(tx, None).await
}

/// The server one profile runs on.
pub(crate) async fn ref_of(tx: &mut Tx, profile: &str) -> Result<Option<RunnerServerRef>, Failure> {
    Ok(refs_of(tx, Some(profile)).await?.remove(profile))
}

async fn refs_of(
    tx: &mut Tx,
    profile: Option<&str>,
) -> Result<HashMap<String, RunnerServerRef>, Failure> {
    let rows: Vec<(String, Uuid, String, String, bool)> = sqlx::query_as(
        "SELECT DISTINCT ON (m.profile) m.profile, s.id, s.provider, s.state, s.burst
         FROM threads.cloud_server_member m
         JOIN threads.cloud_server s ON s.id = m.server_id
         WHERE s.state <> 'failed' AND ($1::text IS NULL OR m.profile = $1)
         ORDER BY m.profile, s.created_at DESC",
    )
    .bind(profile)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(profile, id, provider, state, burst)| {
            Some((
                profile,
                RunnerServerRef {
                    id,
                    provider: ServerProvider::parse(&provider)?,
                    state: ServerState::parse(&state)?,
                    burst,
                },
            ))
        })
        .collect())
}

// ---------------------------------------------------------------------------------------------
// Members and the destroy path (plan D7)

/// Takes the lock admission takes (`threads.capacity_quota`), the first of the lock order of
/// everything that changes who a server serves or destroys it: this lock, the server
/// row, its token row, then the served profiles in name order.
pub(crate) async fn lock_quota(tx: &mut Tx) -> Result<(), Failure> {
    sqlx::query("SELECT id FROM threads.capacity_quota WHERE id = 1 FOR UPDATE")
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Whether any cloud server exists. Instances without one never take the destroy locks.
pub(crate) async fn any(tx: &mut Tx) -> Result<bool, Failure> {
    Ok(
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM threads.cloud_server)")
            .fetch_one(&mut **tx)
            .await?,
    )
}

/// The servers a pairing with this key or backend belongs to: the server whose token it claims
/// and every server with a member of the same key fingerprint or backend identity, by id.
pub(crate) async fn matching(
    tx: &mut Tx,
    fingerprint: &str,
    backend_identity: &str,
    token: Option<Uuid>,
) -> Result<Vec<Uuid>, Failure> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM threads.cloud_server WHERE token_id = $3
         UNION
         SELECT server_id FROM threads.cloud_server_member
          WHERE fingerprint = $1 OR backend_identity = $2
         ORDER BY 1",
    )
    .bind(fingerprint)
    .bind(backend_identity)
    .bind(token)
    .fetch_all(&mut **tx)
    .await?)
}

/// Makes `profile` a member of `server`. A member is never removed, so an existing one stays.
pub(crate) async fn add_member(
    tx: &mut Tx,
    server: Uuid,
    profile: &str,
    fingerprint: &str,
    backend_identity: &str,
    now: Timestamp,
) -> Result<(), Failure> {
    sqlx::query(
        "INSERT INTO threads.cloud_server_member
            (server_id, profile, fingerprint, backend_identity, added_at)
         VALUES ($1, $2, $3, $4, $5) ON CONFLICT (server_id, profile) DO NOTHING",
    )
    .bind(server)
    .bind(profile)
    .bind(fingerprint)
    .bind(backend_identity)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The profiles of the given servers, by server, in name order.
pub(crate) async fn members_of(
    tx: &mut Tx,
    servers: &[Uuid],
) -> Result<HashMap<Uuid, Vec<String>>, Failure> {
    let rows: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT server_id, profile FROM threads.cloud_server_member
         WHERE server_id = ANY($1) ORDER BY profile",
    )
    .bind(servers)
    .fetch_all(&mut **tx)
    .await?;
    let mut out: HashMap<Uuid, Vec<String>> = HashMap::new();
    for (server, profile) in rows {
        out.entry(server).or_default().push(profile);
    }
    Ok(out)
}

/// The live servers (`requested`, `creating`, `running`, `gone`) that have `profile` as a
/// member, by id.
pub(crate) async fn live_servers_of(tx: &mut Tx, profile: &str) -> Result<Vec<Uuid>, Failure> {
    Ok(sqlx::query_scalar(
        "SELECT s.id FROM threads.cloud_server s
         JOIN threads.cloud_server_member m ON m.server_id = s.id
         WHERE m.profile = $1 AND s.state IN ('requested', 'creating', 'running', 'gone')
         ORDER BY s.id",
    )
    .bind(profile)
    .fetch_all(&mut **tx)
    .await?)
}

/// Locks the pairing token row of a server.
pub(crate) async fn lock_token(tx: &mut Tx, token: Uuid) -> Result<(), Failure> {
    sqlx::query("SELECT id FROM threads.runner_pairing_token WHERE id = $1 FOR UPDATE")
        .bind(token)
        .fetch_optional(&mut **tx)
        .await?;
    Ok(())
}

/// Records a destroy request that passed the authorization: the row becomes `to`
/// (`destroying` or `released`). Returns whether it moved.
pub(crate) async fn request_destroy(
    tx: &mut Tx,
    id: Uuid,
    from: &[&str],
    to: &str,
    by: Uuid,
    now: Timestamp,
) -> Result<bool, Failure> {
    let from: Vec<String> = from.iter().map(|s| (*s).to_owned()).collect();
    let done = sqlx::query(
        "UPDATE threads.cloud_server SET
            state = $3, destroy_requested_by = $4, error = NULL, updated_at = $5,
            destroyed_by = CASE WHEN $3 = 'released' THEN $4 END,
            destroyed_at = CASE WHEN $3 = 'released' THEN $5 END
         WHERE id = $1 AND state = ANY($2)",
    )
    .bind(id)
    .bind(&from)
    .bind(to)
    .bind(by)
    .bind(now)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    Ok(done > 0)
}

/// The provider deleted the server (or it was already gone): `destroying` becomes `destroyed`.
pub(crate) async fn finish_destroy(tx: &mut Tx, id: Uuid, now: Timestamp) -> Result<bool, Failure> {
    let done = sqlx::query(
        "UPDATE threads.cloud_server SET state = 'destroyed', error = NULL, updated_at = $2,
            destroyed_by = destroy_requested_by, destroyed_at = $2,
            billing_ended_at = COALESCE(billing_ended_at, $2)
         WHERE id = $1 AND state = 'destroying'",
    )
    .bind(id)
    .bind(now)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    Ok(done > 0)
}
