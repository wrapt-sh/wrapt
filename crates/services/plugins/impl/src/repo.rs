//! The service's SQL: one function per statement, all in the `plugins` schema and run in a
//! transaction of the `harness_plugins` role.

use sqlx::FromRow;
use wrapt_core::Timestamp;
use wrapt_db::Tx;

/// A `plugins.plugin` row.
#[derive(Debug, Clone, FromRow)]
pub(crate) struct PluginRow {
    pub id: String,
    pub marketplace_id: String,
    pub tier: String,
    pub kind: String,
    pub installed_version: String,
    pub state: String,
    pub updated_at: Timestamp,
    /// The foundation whose switch-off disabled this plugin, until its next state change.
    pub cascade_from: Option<String>,
}

impl PluginRow {
    /// A process plugin that was purged: nothing of it is left, so it can be installed again.
    pub(crate) fn is_purged_program(&self) -> bool {
        self.tier == "process" && self.state == "purged"
    }
}

const COLUMNS: &str =
    "id, marketplace_id, tier, kind, installed_version, state, updated_at, cascade_from";

/// Every plugin by id. With `lock`, the rows are locked `FOR UPDATE` in id order, so conflicting
/// transitions serialize on database state (plan amendment A7) and cannot deadlock.
pub(crate) async fn all(tx: &mut Tx, lock: bool) -> Result<Vec<PluginRow>, sqlx::Error> {
    let suffix = if lock { " FOR UPDATE" } else { "" };
    let sql = format!("SELECT {COLUMNS} FROM plugins.plugin ORDER BY id{suffix}");
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .fetch_all(&mut **tx)
        .await
}

/// Sets the state of `id` and returns the updated row. Any state change ends a cascade: the
/// plugin's `cascade_from` is cleared.
pub(crate) async fn set_state(
    tx: &mut Tx,
    id: &str,
    state: &str,
) -> Result<PluginRow, sqlx::Error> {
    set_state_from(tx, id, state, None).await
}

/// Sets the state of `id` and records the foundation (`cascade_from`) whose switch-off caused it;
/// `None` clears the record.
pub(crate) async fn set_state_from(
    tx: &mut Tx,
    id: &str,
    state: &str,
    cascade_from: Option<&str>,
) -> Result<PluginRow, sqlx::Error> {
    let sql = format!(
        "UPDATE plugins.plugin SET state = $2, cascade_from = $3, updated_at = now() \
         WHERE id = $1 RETURNING {COLUMNS}"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .bind(state)
        .bind(cascade_from)
        .fetch_one(&mut **tx)
        .await
}

/// The user who installed `id` (the admin to tell about problems with it).
pub(crate) async fn installed_by(tx: &mut Tx, id: &str) -> Result<Option<uuid::Uuid>, sqlx::Error> {
    sqlx::query_scalar("SELECT installed_by FROM plugins.plugin WHERE id = $1")
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .map(Option::flatten)
}

// Marketplaces (PL3b) ---------------------------------------------------------------------------

/// A `plugins.marketplace` row.
#[derive(Debug, Clone, FromRow)]
pub(crate) struct MarketRow {
    pub id: String,
    pub url: String,
    pub keys: serde_json::Value,
    pub trust: String,
    pub added_at: Timestamp,
    pub subdir: String,
    pub ref_name: Option<String>,
    pub name: Option<String>,
    pub description: Option<String>,
    pub owner: Option<serde_json::Value>,
    pub signed: bool,
    pub index: serde_json::Value,
    pub index_commit: Option<String>,
    pub refreshed_at: Option<Timestamp>,
    pub removed_at: Option<Timestamp>,
    /// The number of the stored index, of a signed marketplace only.
    pub serial: Option<i64>,
    /// The SHA-256 of the file the stored index came from.
    pub index_sha256: Option<String>,
    /// When it was last read, whether that worked or not.
    pub checked_at: Option<Timestamp>,
    /// Why the last read did not work, as the API's `MarketplaceProblem`.
    pub check_error: Option<serde_json::Value>,
}

const MARKET_COLUMNS: &str = "id, url, keys, trust, added_at, subdir, ref_name, name, description, \
    owner, signed, index, index_commit, refreshed_at, removed_at, serial, index_sha256, \
    checked_at, check_error";

/// The transaction-scoped advisory lock that serializes installs and marketplace changes (D13).
/// Lock order: this advisory lock first, then the plugin rows (`all(.., true)`); every lifecycle
/// transition, install and marketplace change follows it, and reads rows and catalog afterwards.
pub(crate) async fn lock_installs(tx: &mut Tx) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('plugins.install'))")
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// The shared side of [`lock_installs`]: whoever holds it keeps every install, transition and purge
/// out until its transaction ends. It reads no table, so a transaction of any role can take it.
pub(crate) async fn hold_installs(tx: &mut Tx) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock_shared(hashtext('plugins.install'))")
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// [`hold_installs`] without a wait: whether the lock was free.
pub(crate) async fn try_hold_installs(tx: &mut Tx) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT pg_try_advisory_xact_lock_shared(hashtext('plugins.install'))")
        .fetch_one(&mut **tx)
        .await
}

/// Every marketplace, those of ours first (removed ones included; the caller filters).
pub(crate) async fn markets(tx: &mut Tx) -> Result<Vec<MarketRow>, sqlx::Error> {
    let sql = format!(
        "SELECT {MARKET_COLUMNS} FROM plugins.marketplace \
         ORDER BY (trust = 'first-party') DESC, id"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .fetch_all(&mut **tx)
        .await
}

/// One marketplace by id.
pub(crate) async fn market(tx: &mut Tx, id: &str) -> Result<Option<MarketRow>, sqlx::Error> {
    let sql = format!("SELECT {MARKET_COLUMNS} FROM plugins.marketplace WHERE id = $1");
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
}

/// What a marketplace row stores from a verified read of its source.
pub(crate) struct MarketWrite<'a> {
    pub id: &'a str,
    pub url: &'a str,
    pub subdir: &'a str,
    pub ref_name: Option<&'a str>,
    pub name: &'a str,
    pub description: Option<&'a str>,
    pub owner: Option<serde_json::Value>,
    pub keys: serde_json::Value,
    pub trust: &'a str,
    pub signed: bool,
    /// The index as it came, with what this Wrapt does not know.
    pub index: &'a serde_json::Value,
    pub index_commit: &'a str,
    pub serial: Option<i64>,
    pub index_sha256: &'a str,
    pub checked_at: Timestamp,
}

/// Inserts a marketplace, or, when a removed row of the same id exists, revives it (D15).
pub(crate) async fn upsert_market(
    tx: &mut Tx,
    w: &MarketWrite<'_>,
    added_by: wrapt_core::id::UserId,
) -> Result<MarketRow, sqlx::Error> {
    let sql = format!(
        "INSERT INTO plugins.marketplace \
           (id, url, keys, trust, added_by, subdir, ref_name, name, description, owner, signed, \
            index, index_commit, serial, index_sha256, checked_at, refreshed_at, removed_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, now(), \
                 NULL) \
         ON CONFLICT (id) DO UPDATE SET \
           url = EXCLUDED.url, keys = EXCLUDED.keys, trust = EXCLUDED.trust, \
           subdir = EXCLUDED.subdir, ref_name = EXCLUDED.ref_name, name = EXCLUDED.name, \
           description = EXCLUDED.description, owner = EXCLUDED.owner, \
           signed = EXCLUDED.signed, index = EXCLUDED.index, \
           index_commit = EXCLUDED.index_commit, serial = EXCLUDED.serial, \
           index_sha256 = EXCLUDED.index_sha256, checked_at = EXCLUDED.checked_at, \
           check_error = NULL, refreshed_at = now(), removed_at = NULL \
         RETURNING {MARKET_COLUMNS}"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(w.id)
        .bind(w.url)
        .bind(&w.keys)
        .bind(w.trust)
        .bind(added_by)
        .bind(w.subdir)
        .bind(w.ref_name)
        .bind(w.name)
        .bind(w.description)
        .bind(&w.owner)
        .bind(w.signed)
        .bind(w.index)
        .bind(w.index_commit)
        .bind(w.serial)
        .bind(w.index_sha256)
        .bind(w.checked_at)
        .fetch_one(&mut **tx)
        .await
}

/// Writes what the build says about its official marketplace. `keep` leaves the stored index, else
/// nothing of the row stays but the day it was added.
pub(crate) async fn write_official(
    tx: &mut Tx,
    id: &str,
    name: &str,
    url: &str,
    keys: &serde_json::Value,
    keep: bool,
) -> Result<(), sqlx::Error> {
    if !keep {
        sqlx::query(
            "UPDATE plugins.marketplace SET description = NULL, owner = NULL, signed = false, \
               index = '{}', index_commit = NULL, serial = NULL, index_sha256 = NULL, \
               refreshed_at = NULL, added_by = NULL, checked_at = NULL, check_error = NULL \
             WHERE id = $1",
        )
        .bind(id)
        .execute(&mut **tx)
        .await?;
    }
    sqlx::query(
        "INSERT INTO plugins.marketplace (id, name, url, keys, trust) \
         VALUES ($1, $2, $3, $4, 'first-party') \
         ON CONFLICT (id) DO UPDATE SET \
           name = EXCLUDED.name, url = EXCLUDED.url, keys = EXCLUDED.keys, \
           trust = EXCLUDED.trust, subdir = '', ref_name = NULL, removed_at = NULL",
    )
    .bind(id)
    .bind(name)
    .bind(url)
    .bind(keys)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Replaces the verified index of a marketplace (a refresh).
pub(crate) async fn refresh_market(
    tx: &mut Tx,
    w: &MarketWrite<'_>,
) -> Result<MarketRow, sqlx::Error> {
    let sql = format!(
        "UPDATE plugins.marketplace SET keys = $2, trust = $3, name = $4, description = $5, \
           owner = $6, signed = $7, index = $8, index_commit = $9, serial = $10, \
           index_sha256 = $11, checked_at = $12, check_error = NULL, refreshed_at = now() \
         WHERE id = $1 RETURNING {MARKET_COLUMNS}"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(w.id)
        .bind(&w.keys)
        .bind(w.trust)
        .bind(w.name)
        .bind(w.description)
        .bind(&w.owner)
        .bind(w.signed)
        .bind(w.index)
        .bind(w.index_commit)
        .bind(w.serial)
        .bind(w.index_sha256)
        .bind(w.checked_at)
        .fetch_one(&mut **tx)
        .await
}

/// Notes that marketplace `id` was read at `at` and why nothing came of it. What is stored of its
/// index stays.
pub(crate) async fn check_failed(
    tx: &mut Tx,
    id: &str,
    at: Timestamp,
    error: &serde_json::Value,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE plugins.marketplace SET checked_at = $2, check_error = $3 \
         WHERE id = $1 AND removed_at IS NULL",
    )
    .bind(id)
    .bind(at)
    .bind(error)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// `(plugin id, state)` of the plugins that came from marketplace `id`.
pub(crate) async fn plugins_of(
    tx: &mut Tx,
    id: &str,
) -> Result<Vec<(String, String, String)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, state, installed_version FROM plugins.plugin WHERE marketplace_id = $1 \
         ORDER BY id",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await
}

/// Deletes the pending builds of a marketplace and returns how many there were.
pub(crate) async fn delete_pending_builds(tx: &mut Tx, id: &str) -> Result<u64, sqlx::Error> {
    Ok(
        sqlx::query("DELETE FROM plugins.pending_build WHERE marketplace_id = $1")
            .bind(id)
            .execute(&mut **tx)
            .await?
            .rows_affected(),
    )
}

/// Deletes a marketplace row.
pub(crate) async fn delete_market(tx: &mut Tx, id: &str) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM plugins.marketplace WHERE id = $1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Hides a marketplace that purged plugins still reference, or whose number has to be known when it
/// comes back.
pub(crate) async fn hide_market(tx: &mut Tx, id: &str) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE plugins.marketplace SET removed_at = now() WHERE id = $1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// `(plugin id, version, sha256)` of every version recorded for the plugins of marketplace `id`.
pub(crate) async fn recorded_versions(
    tx: &mut Tx,
    id: &str,
) -> Result<Vec<(String, String, String)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT v.plugin_id, v.version, v.sha256 FROM plugins.plugin_version v \
         JOIN plugins.plugin p ON p.id = v.plugin_id WHERE p.marketplace_id = $1",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await
}

/// The stored manifests of the installed version of every plugin that is not first-party
/// (D14): `(plugin id, manifest)`.
pub(crate) async fn installed_manifests(
    tx: &mut Tx,
) -> Result<Vec<(String, serde_json::Value)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT p.id, v.manifest FROM plugins.plugin p \
         JOIN plugins.plugin_version v ON v.plugin_id = p.id AND v.version = p.installed_version \
         WHERE p.marketplace_id <> 'first-party' AND v.manifest <> '{}'::jsonb ORDER BY p.id",
    )
    .fetch_all(&mut **tx)
    .await
}

/// `(sha256)` of every version recorded for plugin `id`.
pub(crate) async fn hashes_of(tx: &mut Tx, id: &str) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT DISTINCT sha256 FROM plugins.plugin_version WHERE plugin_id = $1")
        .bind(id)
        .fetch_all(&mut **tx)
        .await
}

/// Whether a version of another plugin that is not purged records `sha256`.
pub(crate) async fn hash_used_by_others(
    tx: &mut Tx,
    id: &str,
    sha256: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM plugins.plugin_version v \
         JOIN plugins.plugin p ON p.id = v.plugin_id \
         WHERE v.sha256 = $2 AND v.plugin_id <> $1 AND p.state <> 'purged')",
    )
    .bind(id)
    .bind(sha256)
    .fetch_one(&mut **tx)
    .await
}

// Install and upgrade (PL3b T5) ------------------------------------------------------------------

/// The content hash recorded for `(plugin, version)`, if the version was ever installed.
pub(crate) async fn recorded_sha(
    tx: &mut Tx,
    id: &str,
    version: &str,
) -> Result<Option<String>, sqlx::Error> {
    // What a build contained says nothing about the packages of a marketplace.
    sqlx::query_scalar(
        "SELECT v.sha256 FROM plugins.plugin_version v JOIN plugins.plugin p ON p.id = v.plugin_id \
         WHERE v.plugin_id = $1 AND v.version = $2 AND p.marketplace_id <> 'first-party'",
    )
    .bind(id)
    .bind(version)
    .fetch_optional(&mut **tx)
    .await
}

/// The stored manifest of `(plugin, version)`.
pub(crate) async fn version_manifest(
    tx: &mut Tx,
    id: &str,
    version: &str,
) -> Result<Option<serde_json::Value>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT manifest FROM plugins.plugin_version WHERE plugin_id = $1 AND version = $2",
    )
    .bind(id)
    .bind(version)
    .fetch_optional(&mut **tx)
    .await
}

/// What an install records about a version.
pub(crate) struct VersionWrite<'a> {
    pub id: &'a str,
    pub version: &'a str,
    pub commit: &'a str,
    pub sha256: &'a str,
    pub manifest: &'a serde_json::Value,
    pub compat: &'a serde_json::Value,
    pub permissions: &'a serde_json::Value,
}

/// Inserts a new plugin row, enabled. A process plugin that was purged takes its old row again.
pub(crate) async fn insert_plugin(
    tx: &mut Tx,
    market: &str,
    w: &VersionWrite<'_>,
    tier: &str,
    kind: &str,
    by: wrapt_core::id::UserId,
) -> Result<PluginRow, sqlx::Error> {
    let sql = format!(
        "INSERT INTO plugins.plugin (id, marketplace_id, tier, kind, installed_version, state, \
           installed_by) VALUES ($1, $2, $3, $4, $5, 'enabled', $6) \
         ON CONFLICT (id) DO UPDATE SET marketplace_id = EXCLUDED.marketplace_id, \
           kind = EXCLUDED.kind, installed_version = EXCLUDED.installed_version, \
           state = 'enabled', installed_by = EXCLUDED.installed_by, installed_at = now(), \
           updated_at = now() \
         WHERE plugin.tier = 'process' AND plugin.state = 'purged' RETURNING {COLUMNS}"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(w.id)
        .bind(market)
        .bind(tier)
        .bind(kind)
        .bind(w.version)
        .bind(by)
        .fetch_one(&mut **tx)
        .await
}

/// Deletes the row that the build of our plugin `id` left in the registry, with its versions: a
/// package of the plugin takes its place in the same transaction. Nothing happens to the row of a
/// package.
pub(crate) async fn give_up_row(tx: &mut Tx, id: &str) -> Result<(), sqlx::Error> {
    let of_a_build: Option<String> = sqlx::query_scalar(
        "SELECT id FROM plugins.plugin WHERE id = $1 AND marketplace_id = 'first-party'",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    if of_a_build.is_none() {
        return Ok(());
    }
    for sql in [
        "DELETE FROM plugins.approval WHERE plugin_id = $1",
        "DELETE FROM plugins.plugin_version WHERE plugin_id = $1",
        "DELETE FROM plugins.plugin WHERE id = $1",
    ] {
        sqlx::query(sql).bind(id).execute(&mut **tx).await?;
    }
    Ok(())
}

/// Records a version and the approval of its permissions. A version already recorded keeps its
/// bytes (immutable versions); its approval is replaced by the latest one.
pub(crate) async fn record_version(
    tx: &mut Tx,
    w: &VersionWrite<'_>,
    by: wrapt_core::id::UserId,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO plugins.plugin_version (plugin_id, version, \"commit\", sha256, manifest, compat) \
         VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT (plugin_id, version) DO NOTHING",
    )
    .bind(w.id)
    .bind(w.version)
    .bind(w.commit)
    .bind(w.sha256)
    .bind(w.manifest)
    .bind(w.compat)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "INSERT INTO plugins.approval (plugin_id, version, permissions, approved_by) \
         VALUES ($1, $2, $3, $4) ON CONFLICT (plugin_id, version) DO UPDATE SET \
           permissions = EXCLUDED.permissions, approved_by = EXCLUDED.approved_by, \
           approved_at = now()",
    )
    .bind(w.id)
    .bind(w.version)
    .bind(w.permissions)
    .bind(by)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Points a plugin at another recorded version.
pub(crate) async fn set_installed_version(
    tx: &mut Tx,
    id: &str,
    version: &str,
) -> Result<PluginRow, sqlx::Error> {
    let sql = format!(
        "UPDATE plugins.plugin SET installed_version = $2, updated_at = now() WHERE id = $1 \
         RETURNING {COLUMNS}"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .bind(version)
        .fetch_one(&mut **tx)
        .await
}

/// Records (or refreshes) a native plugin's request to be built in; returns `requested_at`.
pub(crate) async fn upsert_pending_build(
    tx: &mut Tx,
    market: &str,
    w: &VersionWrite<'_>,
    by: wrapt_core::id::UserId,
    instructions: &serde_json::Value,
) -> Result<Timestamp, sqlx::Error> {
    sqlx::query_scalar(
        "INSERT INTO plugins.pending_build \
           (plugin_id, version, marketplace_id, \"commit\", sha256, manifest, requested_by, \
            instructions) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
         ON CONFLICT (plugin_id, version, marketplace_id) DO UPDATE SET \
           \"commit\" = EXCLUDED.\"commit\", sha256 = EXCLUDED.sha256, \
           manifest = EXCLUDED.manifest, requested_by = EXCLUDED.requested_by, \
           instructions = EXCLUDED.instructions, requested_at = now() \
         RETURNING requested_at",
    )
    .bind(w.id)
    .bind(w.version)
    .bind(market)
    .bind(w.commit)
    .bind(w.sha256)
    .bind(w.manifest)
    .bind(by)
    .bind(instructions)
    .fetch_one(&mut **tx)
    .await
}

/// A pending build as stored.
#[derive(Debug, FromRow)]
pub(crate) struct PendingRow {
    pub plugin_id: String,
    pub version: String,
    pub marketplace_id: String,
    pub commit: String,
    pub sha256: String,
    /// `manifest->'plugin'->>'name'`.
    pub name: Option<String>,
    /// The steps recorded at request time; `None` for a request from before the column.
    pub instructions: Option<serde_json::Value>,
    pub requested_at: Timestamp,
}

/// The pending builds of a marketplace, newest request first.
pub(crate) async fn pending_builds(
    tx: &mut Tx,
    market: &str,
) -> Result<Vec<PendingRow>, sqlx::Error> {
    sqlx::query_as(
        "SELECT plugin_id, version, marketplace_id, \"commit\", sha256, \
                manifest->'plugin'->>'name' AS name, instructions, requested_at \
         FROM plugins.pending_build WHERE marketplace_id = $1 \
         ORDER BY requested_at DESC, plugin_id, version",
    )
    .bind(market)
    .fetch_all(&mut **tx)
    .await
}
