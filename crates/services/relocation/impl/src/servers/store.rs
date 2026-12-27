//! `relocation.server` reads and writes (OV4g plan D3). The app drives the creation and the
//! reconcile job (it owns the cloud connections and the move itself); it reaches the table only
//! through [`Servers`] (ADR-0002). The setup code T is sealed under the seal key and is set to
//! NULL when the row settles, so it never outlives its use; only its SHA-256 left the database.

use std::sync::Arc;

use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::time::{Clock, Timestamp};
use wrapt_db::{Db, Tx};
use wrapt_relocation_api::{AddressKind, AttemptState, ServerProvider, ServerState};

use crate::crypto::{Sealed, Sealer};
use crate::{RelocationError, SCHEMA};

/// One `relocation.server` row. Nothing secret: the sealed code is never part of it.
#[derive(Debug, Clone)]
pub struct ServerRow {
    /// The row.
    pub id: Uuid,
    /// Where the server comes from.
    pub provider: ServerProvider,
    /// The name the admin gave it.
    pub name: String,
    /// The region (DigitalOcean, AWS).
    pub region: Option<String>,
    /// The size slug (DigitalOcean) or instance type (AWS).
    pub size: Option<String>,
    /// The hourly price, when the provider told.
    pub price_hourly: Option<f64>,
    /// The app origin.
    pub address: String,
    /// The files origin.
    pub files_address: String,
    /// How the address is certified.
    pub address_kind: AddressKind,
    /// Where it stands.
    pub state: ServerState,
    /// The provider's id of the machine.
    pub provider_ref: Option<String>,
    /// The machine's public IPv4 address.
    pub public_ipv4: Option<String>,
    /// The cloud account used.
    pub connection_id: Option<Uuid>,
    /// `org` or `user`.
    pub connection_scope: Option<String>,
    /// When the setup code stops being accepted.
    pub code_expires_at: Timestamp,
    /// The tag the machine carries at the provider.
    pub tag: String,
    /// Why it failed, or what is being waited for.
    pub error: Option<String>,
    /// The admin who created it.
    pub created_by: Option<Uuid>,
    /// When.
    pub created_at: Timestamp,
    /// The last change.
    pub updated_at: Timestamp,
    /// The last look at the provider.
    pub last_checked_at: Option<Timestamp>,
    /// The move attempt that connected it.
    pub attempt_id: Option<Uuid>,
    /// The pairing of the machine a `paired` server is (OV4g2).
    pub pairing: Option<Uuid>,
    /// The install grant issued for the row: the install's id on the machine.
    pub grant: Option<Uuid>,
    /// Where the install is, as the machine reported it last.
    pub install_step: Option<String>,
    /// A removal sent to the machine and not yet confirmed (the removal grant's id).
    pub remove_grant: Option<Uuid>,
    /// The fingerprint of the server's target key, checked when it was connected (a server on
    /// the home network, ADR-0125 R1).
    pub fingerprint: Option<String>,
}

const COLUMNS: &str = "id, provider, name, region, size, price_hourly, address, files_address, \
    address_kind, state, provider_ref, public_ipv4, connection_id, connection_scope, \
    code_expires_at, tag, error, created_by, created_at, updated_at, last_checked_at, attempt_id, \
    pairing_id, grant_id, install_step, remove_grant, fingerprint";

fn bad(what: &str) -> RelocationError {
    RelocationError::Invalid(format!("a server row has an unknown {what}"))
}

impl ServerRow {
    fn from_row(row: &sqlx::postgres::PgRow) -> Result<Self, RelocationError> {
        let provider: String = row.try_get("provider")?;
        let kind: String = row.try_get("address_kind")?;
        let state: String = row.try_get("state")?;
        Ok(Self {
            id: row.try_get("id")?,
            provider: ServerProvider::parse(&provider).ok_or_else(|| bad("provider"))?,
            name: row.try_get("name")?,
            region: row.try_get("region")?,
            size: row.try_get("size")?,
            price_hourly: row.try_get("price_hourly")?,
            address: row.try_get("address")?,
            files_address: row.try_get("files_address")?,
            address_kind: AddressKind::parse(&kind).ok_or_else(|| bad("address kind"))?,
            state: ServerState::parse(&state).ok_or_else(|| bad("state"))?,
            provider_ref: row.try_get("provider_ref")?,
            public_ipv4: row.try_get("public_ipv4")?,
            connection_id: row.try_get("connection_id")?,
            connection_scope: row.try_get("connection_scope")?,
            code_expires_at: row.try_get("code_expires_at")?,
            tag: row.try_get("tag")?,
            error: row.try_get("error")?,
            created_by: row.try_get("created_by")?,
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
            last_checked_at: row.try_get("last_checked_at")?,
            attempt_id: row.try_get("attempt_id")?,
            pairing: row.try_get("pairing_id")?,
            grant: row.try_get("grant_id")?,
            install_step: row.try_get("install_step")?,
            remove_grant: row.try_get("remove_grant")?,
            fingerprint: row.try_get("fingerprint")?,
        })
    }
}

/// What a new row is made from.
#[derive(Debug, Clone)]
pub struct NewServerRow {
    /// The id (UUIDv7).
    pub id: Uuid,
    /// Where it comes from.
    pub provider: ServerProvider,
    /// The name.
    pub name: String,
    /// The region.
    pub region: Option<String>,
    /// The size or instance type.
    pub size: Option<String>,
    /// The hourly price.
    pub price_hourly: Option<f64>,
    /// The app origin.
    pub address: String,
    /// The files origin.
    pub files_address: String,
    /// How the address is certified.
    pub address_kind: AddressKind,
    /// The cloud account.
    pub connection_id: Option<Uuid>,
    /// `org` or `user`.
    pub connection_scope: Option<String>,
    /// When the setup code expires.
    pub code_expires_at: Timestamp,
    /// The tag at the provider.
    pub tag: String,
    /// The admin.
    pub created_by: Uuid,
    /// The pairing of the machine (a `paired` server).
    pub pairing: Option<Uuid>,
}

/// Why a row was not inserted.
#[derive(Debug)]
pub enum InsertError {
    /// A live server already has this name.
    NameTaken,
    /// A live server already runs, or is being installed, on this paired machine.
    PairingTaken,
    /// Anything else.
    Other(RelocationError),
}

/// What to write when a server changes state.
#[derive(Debug, Clone, Default)]
pub struct Change<'a> {
    /// The provider's id of the machine.
    pub provider_ref: Option<&'a str>,
    /// Its public IPv4 address.
    pub public_ipv4: Option<&'a str>,
    /// `Some("")` clears the error.
    pub error: Option<&'a str>,
    /// Marks the time of the last look at the provider.
    pub checked: bool,
    /// Forgets the sealed setup code.
    pub clear_token: bool,
    /// The attempt that connected it.
    pub attempt_id: Option<Uuid>,
    /// The install grant issued for the row (a `paired` server).
    pub grant_id: Option<Uuid>,
    /// Where the install is; `Some("")` clears it.
    pub install_step: Option<&'a str>,
    /// A removal sent to the machine and not yet confirmed (a `paired` server).
    pub remove_grant: Option<Uuid>,
    /// Forgets the removal grant: the machine confirmed or refused it.
    pub clear_remove_grant: bool,
}

/// The server repository of this process.
#[derive(Clone)]
pub struct Servers {
    db: Db,
    clock: Arc<dyn Clock>,
    sealer: Result<Sealer, String>,
}

impl std::fmt::Debug for Servers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Servers").finish_non_exhaustive()
    }
}

impl Servers {
    /// A repository over `db`; `sealer` is the seal key's, or why there is none.
    #[must_use]
    pub fn new(db: Db, clock: Arc<dyn Clock>, sealer: Result<Sealer, String>) -> Self {
        Self { db, clock, sealer }
    }

    fn cx(&self) -> Ctx {
        Ctx::system("relocation.servers", Arc::clone(&self.clock))
    }

    async fn tx(&self) -> Result<Tx, RelocationError> {
        Ok(Tx::begin(&self.db, SCHEMA, &self.cx()).await?)
    }

    /// Inserts a `requested` row with `code` sealed (the setup code T).
    ///
    /// # Errors
    /// [`InsertError::NameTaken`] when a live server holds the name.
    pub async fn insert(&self, new: &NewServerRow, code: &str) -> Result<(), InsertError> {
        let sealer = self
            .sealer
            .as_ref()
            .map_err(|e| InsertError::Other(RelocationError::Invalid(e.clone())))?;
        let sealed = sealer
            .seal(
                "server-token",
                "relocation.server",
                &new.id.to_string(),
                code.as_bytes(),
            )
            .map_err(|e| InsertError::Other(RelocationError::Invalid(e.to_string())))?;
        let now = self.clock.now();
        let mut tx = self.tx().await.map_err(InsertError::Other)?;
        let result = sqlx::query(
            "INSERT INTO relocation.server \
               (id, provider, name, region, size, price_hourly, address, files_address, \
                address_kind, state, connection_id, connection_scope, token_sealed, token_nonce, \
                code_expires_at, tag, created_by, created_at, updated_at, pairing_id) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 'requested', $10, $11, $12, $13, $14, \
                     $15, $16, $17, $17, $18)",
        )
        .bind(new.id)
        .bind(new.provider.as_str())
        .bind(&new.name)
        .bind(&new.region)
        .bind(&new.size)
        .bind(new.price_hourly)
        .bind(&new.address)
        .bind(&new.files_address)
        .bind(new.address_kind.as_str())
        .bind(new.connection_id)
        .bind(&new.connection_scope)
        .bind(&sealed.ciphertext)
        .bind(&sealed.nonce)
        .bind(new.code_expires_at)
        .bind(&new.tag)
        .bind(new.created_by)
        .bind(now)
        .bind(new.pairing)
        .execute(&mut *tx)
        .await;
        match result {
            Ok(_) => tx.commit().await.map_err(|e| InsertError::Other(e.into())),
            Err(sqlx::Error::Database(e)) if e.is_unique_violation() => {
                if e.constraint() == Some("server_live_pairing") {
                    Err(InsertError::PairingTaken)
                } else {
                    Err(InsertError::NameTaken)
                }
            }
            Err(e) => Err(InsertError::Other(e.into())),
        }
    }

    /// One server by id.
    ///
    /// # Errors
    /// A database failure.
    pub async fn get(&self, id: Uuid) -> Result<Option<ServerRow>, RelocationError> {
        let mut tx = self.tx().await?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM relocation.server WHERE id = $1"
        )))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        row.as_ref().map(ServerRow::from_row).transpose()
    }

    /// The servers the page lists: the ones not over first, then the most recent others.
    ///
    /// # Errors
    /// A database failure.
    pub async fn list(&self) -> Result<Vec<ServerRow>, RelocationError> {
        let mut tx = self.tx().await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM relocation.server ORDER BY created_at DESC, id DESC LIMIT 50"
        )))
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        rows.iter().map(ServerRow::from_row).collect()
    }

    /// The rows the reconcile job works on, oldest first, and the `destroying` ones it finishes.
    ///
    /// # Errors
    /// A database failure.
    pub async fn unsettled(&self) -> Result<Vec<ServerRow>, RelocationError> {
        let mut tx = self.tx().await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM relocation.server \
             WHERE state IN ('requested', 'creating', 'installing', 'waiting_dns', \
                             'waiting_tls', 'answering') \
             ORDER BY created_at, id"
        )))
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        rows.iter().map(ServerRow::from_row).collect()
    }

    /// The `paired` rows the driver works on, oldest first (OV4g2): not over, not yet connected.
    ///
    /// # Errors
    /// A database failure.
    pub async fn paired_unsettled(&self) -> Result<Vec<ServerRow>, RelocationError> {
        let mut tx = self.tx().await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM relocation.server \
             WHERE provider = 'paired' \
               AND state IN ('requested', 'installing', 'waiting_tls', 'answering') \
             ORDER BY created_at, id"
        )))
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        rows.iter().map(ServerRow::from_row).collect()
    }

    /// The state of the live `paired` row of a machine (the one `server_live_pairing` allows),
    /// if any.
    ///
    /// # Errors
    /// A database failure.
    pub async fn paired_live_state(
        &self,
        pairing: Uuid,
    ) -> Result<Option<ServerState>, RelocationError> {
        let mut tx = self.tx().await?;
        let state: Option<String> = sqlx::query_scalar(
            "SELECT state FROM relocation.server WHERE pairing_id = $1 \
               AND state NOT IN ('failed', 'gone', 'destroyed', 'released')",
        )
        .bind(pairing)
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(state.as_deref().and_then(ServerState::parse))
    }

    /// The `paired` rows with a removal the machine has not confirmed yet, in any state (the
    /// driver asks the machine about each).
    ///
    /// # Errors
    /// A database failure.
    pub async fn paired_removing(&self) -> Result<Vec<ServerRow>, RelocationError> {
        let mut tx = self.tx().await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM relocation.server \
             WHERE provider = 'paired' AND remove_grant IS NOT NULL \
             ORDER BY created_at, id"
        )))
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        rows.iter().map(ServerRow::from_row).collect()
    }

    /// The `paired` rows a deferred "Start over" left `destroying` with no removal sent yet
    /// (OV4g4): the driver sends it, in any process.
    ///
    /// # Errors
    /// A database failure.
    pub async fn paired_destroy_asked(&self) -> Result<Vec<ServerRow>, RelocationError> {
        let mut tx = self.tx().await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM relocation.server \
             WHERE provider = 'paired' AND state = 'destroying' AND remove_grant IS NULL \
             ORDER BY created_at, id"
        )))
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        rows.iter().map(ServerRow::from_row).collect()
    }

    /// The `paired` rows that were released while their pairing is known (OV4g3): the driver
    /// asks threads to clear a reservation a released row left, once its pairing ended.
    ///
    /// # Errors
    /// A database failure.
    pub async fn paired_released(&self) -> Result<Vec<ServerRow>, RelocationError> {
        let mut tx = self.tx().await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM relocation.server \
             WHERE provider = 'paired' AND state = 'released' AND pairing_id IS NOT NULL \
             ORDER BY created_at, id"
        )))
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        rows.iter().map(ServerRow::from_row).collect()
    }

    /// The live `paired` row whose app origin is `address` (the `Via::Link` transport finds the
    /// pairing to send over from it): not failed, gone, destroyed or released.
    ///
    /// # Errors
    /// A database failure.
    pub async fn paired_by_address(
        &self,
        address: &str,
    ) -> Result<Option<ServerRow>, RelocationError> {
        let mut tx = self.tx().await?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM relocation.server \
             WHERE provider = 'paired' AND address = $1 \
               AND state NOT IN ('failed', 'gone', 'destroyed', 'released') \
             ORDER BY created_at DESC LIMIT 1"
        )))
        .bind(address)
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        row.as_ref().map(ServerRow::from_row).transpose()
    }

    /// Moves the server to `to` when it is in one of `from`. Returns whether it moved.
    ///
    /// # Errors
    /// A database failure.
    pub async fn set_state(
        &self,
        id: Uuid,
        from: &[ServerState],
        to: ServerState,
        change: &Change<'_>,
    ) -> Result<bool, RelocationError> {
        let from: Vec<&str> = from.iter().map(|s| s.as_str()).collect();
        let mut tx = self.tx().await?;
        let moved = Self::write(&mut tx, id, Some((&from, to)), change, self.clock.now()).await?;
        tx.commit().await?;
        Ok(moved)
    }

    /// Takes the connect lease of an own home-network server in `answering` until `until`: one
    /// connect at a time. `false` when the row is not
    /// such a server in `answering`, or another connect holds a lease that has not run out.
    ///
    /// # Errors
    /// A database failure.
    pub async fn lease_connect(&self, id: Uuid, until: Timestamp) -> Result<bool, RelocationError> {
        let now = self.clock.now();
        let mut tx = self.tx().await?;
        let result = sqlx::query(
            "UPDATE relocation.server SET connect_until = $3 \
             WHERE id = $1 AND state = 'answering' AND provider = 'own' \
               AND address_kind = 'home_network' \
               AND (connect_until IS NULL OR connect_until <= $2)",
        )
        .bind(id)
        .bind(now)
        .bind(until)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(result.rows_affected() == 1)
    }

    /// Gives the connect lease back (a state change gives it back by itself).
    ///
    /// # Errors
    /// A database failure.
    pub async fn end_connect(&self, id: Uuid) -> Result<(), RelocationError> {
        let mut tx = self.tx().await?;
        sqlx::query("UPDATE relocation.server SET connect_until = NULL WHERE id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Records facts without a state change (the address seen, the last look, a note).
    ///
    /// # Errors
    /// A database failure.
    pub async fn note(&self, id: Uuid, change: &Change<'_>) -> Result<(), RelocationError> {
        let mut tx = self.tx().await?;
        Self::write(&mut tx, id, None, change, self.clock.now()).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn write(
        tx: &mut Tx,
        id: Uuid,
        state: Option<(&[&str], ServerState)>,
        change: &Change<'_>,
        now: Timestamp,
    ) -> Result<bool, RelocationError> {
        let (from, to): (Vec<String>, Option<&str>) = match state {
            Some((from, to)) => (
                from.iter().map(|s| (*s).to_owned()).collect(),
                Some(to.as_str()),
            ),
            None => (Vec::new(), None),
        };
        let result = sqlx::query(
            "UPDATE relocation.server SET \
               state = COALESCE($3, state), \
               provider_ref = COALESCE($4, provider_ref), \
               public_ipv4 = COALESCE($5, public_ipv4), \
               error = CASE WHEN $6::text IS NULL THEN error WHEN $6 = '' THEN NULL ELSE $6 END, \
               last_checked_at = CASE WHEN $7 THEN $2 ELSE last_checked_at END, \
               token_sealed = CASE WHEN $8 THEN NULL ELSE token_sealed END, \
               token_nonce = CASE WHEN $8 THEN NULL ELSE token_nonce END, \
               attempt_id = COALESCE($9, attempt_id), \
               grant_id = COALESCE($11, grant_id), \
               install_step = CASE WHEN $12::text IS NULL THEN install_step \
                                   WHEN $12 = '' THEN NULL ELSE $12 END, \
               remove_grant = CASE WHEN $13 THEN NULL ELSE COALESCE($14, remove_grant) END, \
               connect_until = CASE WHEN $3::text IS NULL THEN connect_until ELSE NULL END, \
               updated_at = $2 \
             WHERE id = $1 AND ($3::text IS NULL OR state = ANY($10))",
        )
        .bind(id)
        .bind(now)
        .bind(to)
        .bind(change.provider_ref)
        .bind(change.public_ipv4)
        .bind(change.error)
        .bind(change.checked)
        .bind(change.clear_token)
        .bind(change.attempt_id)
        .bind(&from)
        .bind(change.grant_id)
        .bind(change.install_step)
        .bind(change.clear_remove_grant)
        .bind(change.remove_grant)
        .execute(&mut **tx)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// The setup code of `id`, opened; `None` once it was forgotten.
    ///
    /// # Errors
    /// [`RelocationError::Invalid`] when it does not open (the seal key changed).
    pub async fn open_token(&self, id: Uuid) -> Result<Option<String>, RelocationError> {
        let sealer = self
            .sealer
            .as_ref()
            .map_err(|e| RelocationError::Invalid(e.clone()))?;
        let mut tx = self.tx().await?;
        let row =
            sqlx::query("SELECT token_sealed, token_nonce FROM relocation.server WHERE id = $1")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?;
        tx.rollback().await?;
        let Some(row) = row else { return Ok(None) };
        let (Some(ciphertext), Some(nonce)) = (
            row.try_get::<Option<Vec<u8>>, _>("token_sealed")?,
            row.try_get::<Option<Vec<u8>>, _>("token_nonce")?,
        ) else {
            return Ok(None);
        };
        let plain = sealer
            .open(
                "server-token",
                "relocation.server",
                &id.to_string(),
                &Sealed { nonce, ciphertext },
            )
            .map_err(|_| RelocationError::Invalid("the seal key changed".into()))?;
        String::from_utf8(plain)
            .map(Some)
            .map_err(|_| RelocationError::Invalid("the setup code is unreadable".into()))
    }

    /// Whether the sealed code is still held (a test and the view read it).
    ///
    /// # Errors
    /// A database failure.
    pub async fn has_token(&self, id: Uuid) -> Result<bool, RelocationError> {
        let mut tx = self.tx().await?;
        let held: Option<bool> = sqlx::query_scalar(
            "SELECT token_sealed IS NOT NULL FROM relocation.server WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(held.unwrap_or(false))
    }

    /// The newest attempt whose target came from server `id`, with its state.
    ///
    /// # Errors
    /// A database failure.
    pub async fn attempt_of(
        &self,
        id: Uuid,
    ) -> Result<Option<(Uuid, AttemptState)>, RelocationError> {
        let mut tx = self.tx().await?;
        let row = sqlx::query(
            "SELECT id, state FROM relocation.attempt WHERE server_id = $1 \
             ORDER BY created_at DESC LIMIT 1",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        row.map(|r| {
            let state: String = r.try_get("state")?;
            Ok((
                r.try_get("id")?,
                AttemptState::parse(&state).ok_or_else(|| {
                    RelocationError::Invalid("an attempt has an unknown state".into())
                })?,
            ))
        })
        .transpose()
    }
}
