//! The raw archive and crypto-shredding (plan DT7c D8, ADR-0074 section 7).
//!
//! Every object the raw writer inserts, and every event body Revenue records, becomes one NDJSON
//! line in `revenue.archive_outbox`, in the transaction that writes it. The `revenue.archive_flush`
//! job (every minute) claims the queued lines in a short transaction, writes the lines of one
//! source, kind and hour as one zstd object through the [`RawArchive`] seam with no transaction
//! open, and deletes them in a second short transaction (`archive_claim.rs`). Before a line is
//! queued, the personal fields of its payload (see [`crate::pii`]) move into `pii`, sealed with
//! AES-256-GCM under the customer's data key from `revenue.pii_key`; the key itself is wrapped by
//! the [`KeyWrapper`] seam. Erasing a customer deletes the key, so the archive needs no rewrite.
//!
//! The same hook is the privacy check of D9: for a customer with a tombstone, the payload of the
//! row is pseudonymised before the ClickHouse insert, the archive line carries no `pii`, and no
//! key is created.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use aws_lc_rs::rand;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use futures_core::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::time::{Clock, Timestamp};
use wrapt_db::Tx;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};
use zeroize::Zeroizing;

use crate::RevenueDeps;
use crate::archive_claim::FlushError;
use crate::pii::{self, hex, pii_fields, table_of_object};
use crate::raw::columns::{ColumnsError, Provenance, extract, invoice_line};
use crate::raw::{EventRecord, FetchReason, RawRow, SourceRef, Table, WriteError, WriteHooks};
use crate::service::Service;

/// The job kind of the minute flush.
pub const ARCHIVE_FLUSH: &str = "revenue.archive_flush";
/// The most lines one flush run takes.
pub(crate) const FLUSH_BATCH: i64 = 20_000;
/// zstd level of the archive objects.
pub(crate) const ZSTD_LEVEL: i32 = 3;
/// The kind (and object type) of an archived event body.
pub const EVENT_KIND: &str = "events";

// ---- the seams --------------------------------------------------------------------------------

/// The archive object store failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ArchiveError {
    /// The object does not exist.
    #[error("the archive object does not exist")]
    NotFound,
    /// The store is unavailable.
    #[error("the archive store is unavailable: {0}")]
    Unavailable(String),
}

/// The archive's object store (plan D1; the composition root fills it from the files store,
/// bucket `<files prefix>-revenue-raw`).
#[async_trait]
pub trait RawArchive: Send + Sync {
    /// Writes (or overwrites) an object.
    ///
    /// # Errors
    /// [`ArchiveError::Unavailable`].
    async fn put(&self, key: &str, bytes: Vec<u8>) -> Result<(), ArchiveError>;

    /// Reads an object.
    ///
    /// # Errors
    /// [`ArchiveError::NotFound`], [`ArchiveError::Unavailable`].
    async fn get(&self, key: &str) -> Result<Vec<u8>, ArchiveError>;

    /// The keys under `prefix`, sorted.
    ///
    /// # Errors
    /// [`ArchiveError::Unavailable`].
    async fn list(&self, prefix: &str) -> Result<Vec<String>, ArchiveError>;

    /// Deletes an object with every version of it (the plugin purge, ADR-0115). Deleting an object
    /// that does not exist succeeds.
    ///
    /// # Errors
    /// [`ArchiveError::Unavailable`].
    async fn delete(&self, key: &str) -> Result<(), ArchiveError>;
}

/// A key operation failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KeyError {
    /// The wrapped key names a master key this wrapper does not hold.
    #[error("the key was wrapped under a different master key")]
    Mismatch,
    /// The blob does not authenticate (tampered, or bound to other data).
    #[error("the key does not authenticate")]
    Decrypt,
    /// No master key is configured, or the provider failed.
    #[error("the key wrapper is unavailable: {0}")]
    Unavailable(String),
}

/// A data key under the master key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrappedKey {
    /// Names the master key (`revenue.pii_key.key_ref`).
    pub key_ref: String,
    /// The opaque blob.
    pub blob: Vec<u8>,
}

/// Wraps and unwraps per-customer data keys (plan D1). Development: [`LocalKeyWrapper`]; a KMS
/// wrapper arrives with the production track.
#[async_trait]
pub trait KeyWrapper: Send + Sync {
    /// Wraps `key`, bound to `aad` (the source and customer it protects).
    ///
    /// # Errors
    /// [`KeyError::Unavailable`].
    async fn wrap(&self, key: &[u8; 32], aad: &[u8]) -> Result<WrappedKey, KeyError>;

    /// Unwraps a key that [`wrap`](Self::wrap) produced.
    ///
    /// # Errors
    /// [`KeyError::Mismatch`], [`KeyError::Decrypt`], [`KeyError::Unavailable`].
    async fn unwrap(
        &self,
        key_ref: &str,
        blob: &[u8],
        aad: &[u8],
    ) -> Result<Zeroizing<[u8; 32]>, KeyError>;
}

fn gcm(key: &[u8; 32]) -> Result<LessSafeKey, KeyError> {
    UnboundKey::new(&AES_256_GCM, key)
        .map(LessSafeKey::new)
        .map_err(|_| KeyError::Unavailable("cipher key".to_owned()))
}

/// `nonce || ciphertext || tag`.
fn gcm_seal(key: &[u8; 32], aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, KeyError> {
    let mut nonce = [0u8; NONCE_LEN];
    rand::fill(&mut nonce).map_err(|_| KeyError::Unavailable("random source".to_owned()))?;
    let mut buffer = plaintext.to_vec();
    gcm(key)?
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(aad),
            &mut buffer,
        )
        .map_err(|_| KeyError::Unavailable("seal".to_owned()))?;
    let mut out = nonce.to_vec();
    out.extend(buffer);
    Ok(out)
}

fn gcm_open(key: &[u8; 32], aad: &[u8], blob: &[u8]) -> Result<Zeroizing<Vec<u8>>, KeyError> {
    if blob.len() <= NONCE_LEN {
        return Err(KeyError::Decrypt);
    }
    let (nonce, ciphertext) = blob.split_at(NONCE_LEN);
    let nonce: [u8; NONCE_LEN] = nonce.try_into().map_err(|_| KeyError::Decrypt)?;
    let mut buffer = Zeroizing::new(ciphertext.to_vec());
    let len = gcm(key)?
        .open_in_place(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(aad),
            &mut buffer,
        )
        .map_err(|_| KeyError::Decrypt)?
        .len();
    buffer.truncate(len);
    Ok(buffer)
}

/// The development key wrapper: one master key from configuration, AES-256-GCM wrapping (the
/// integrations `LocalKeyProvider` approach).
pub struct LocalKeyWrapper {
    key: Zeroizing<[u8; 32]>,
    key_ref: String,
}

impl std::fmt::Debug for LocalKeyWrapper {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalKeyWrapper")
            .field("key_ref", &self.key_ref)
            .finish_non_exhaustive()
    }
}

impl LocalKeyWrapper {
    /// A wrapper under `master_key`; its key reference is `local:` and eight hex digits of the
    /// key's SHA-256.
    #[must_use]
    pub fn new(master_key: [u8; 32]) -> Self {
        let digest = Sha256::digest(master_key);
        Self {
            key: Zeroizing::new(master_key),
            key_ref: format!("local:{}", hex(&digest[..4])),
        }
    }

    /// A wrapper under the base64 of 32 bytes; `None` for anything else.
    #[must_use]
    pub fn from_base64(text: &str) -> Option<Self> {
        let bytes = BASE64.decode(text.trim()).ok()?;
        let key: [u8; 32] = bytes.try_into().ok()?;
        Some(Self::new(key))
    }
}

#[async_trait]
impl KeyWrapper for LocalKeyWrapper {
    async fn wrap(&self, key: &[u8; 32], aad: &[u8]) -> Result<WrappedKey, KeyError> {
        Ok(WrappedKey {
            key_ref: self.key_ref.clone(),
            blob: gcm_seal(&self.key, aad, key)?,
        })
    }

    async fn unwrap(
        &self,
        key_ref: &str,
        blob: &[u8],
        aad: &[u8],
    ) -> Result<Zeroizing<[u8; 32]>, KeyError> {
        if key_ref != self.key_ref {
            return Err(KeyError::Mismatch);
        }
        let plain = gcm_open(&self.key, aad, blob)?;
        let key: [u8; 32] = plain.as_slice().try_into().map_err(|_| KeyError::Decrypt)?;
        Ok(Zeroizing::new(key))
    }
}

/// The wrapper of an installation with no master key: every call fails, so a write that needs a
/// data key is refused (fail closed) and nothing is archived in plaintext.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoKeyWrapper;

#[async_trait]
impl KeyWrapper for NoKeyWrapper {
    async fn wrap(&self, _key: &[u8; 32], _aad: &[u8]) -> Result<WrappedKey, KeyError> {
        Err(KeyError::Unavailable(
            "[revenue.archive] master_key is not configured".to_owned(),
        ))
    }

    async fn unwrap(
        &self,
        _key_ref: &str,
        _blob: &[u8],
        _aad: &[u8],
    ) -> Result<Zeroizing<[u8; 32]>, KeyError> {
        Err(KeyError::Unavailable(
            "[revenue.archive] master_key is not configured".to_owned(),
        ))
    }
}

// ---- the archive line -------------------------------------------------------------------------

/// The sealed personal fields of a line. Only the field names are readable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sealed {
    /// Layout version.
    pub v: u8,
    /// Which fields moved out of `payload`.
    pub fields: Vec<String>,
    /// `nonce || ciphertext || tag` of the JSON object of the fields, base64.
    pub ct: String,
}

/// One line of an archive object (ADR-0074 section 7, plus `meta` for what a replay cannot read
/// from the payload).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArchiveLine {
    /// `_fetched_at`, epoch milliseconds.
    pub fetched_at: i64,
    /// `_fetch_reason`.
    pub reason: String,
    /// `_event_id`.
    pub event_id: String,
    /// `_api_version`.
    pub api_version: String,
    /// The raw table without its `stripe_` prefix (`customers`), or `event`.
    pub object_type: String,
    /// The object id.
    pub id: String,
    /// The Stripe customer, or `""`.
    pub customer_id: String,
    /// The object without its personal fields.
    pub payload: Value,
    /// The personal fields, sealed.
    #[serde(default)]
    pub pii: Option<Sealed>,
    /// `deleted` for a tombstone; `invoice_id` and `line_order` for an invoice line.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub meta: Map<String, Value>,
}

/// The kind of a table's lines: the table name without `stripe_`.
#[must_use]
pub fn kind_of(table: Table) -> &'static str {
    table.name().strip_prefix("stripe_").unwrap_or(table.name())
}

fn table_of_kind(kind: &str) -> Option<Table> {
    Table::ALL.into_iter().find(|t| kind_of(*t) == kind)
}

fn pii_aad(source: &str, customer: &str, object_type: &str, id: &str) -> Vec<u8> {
    format!("harness.revenue.pii|{source}|{customer}|{object_type}|{id}").into_bytes()
}

fn key_aad(source: Uuid, customer: &str) -> Vec<u8> {
    format!("harness.revenue.pii_key|{source}|{customer}").into_bytes()
}

fn io(error: &(impl std::fmt::Display + ?Sized)) -> WriteError {
    tracing::error!(error = %error, "revenue archive");
    WriteError::Unavailable
}

/// Seals `fields` for a line.
fn seal_fields(
    dek: &[u8; 32],
    aad: &[u8],
    fields: &Map<String, Value>,
) -> Result<Sealed, KeyError> {
    let plaintext = Zeroizing::new(serde_json::to_vec(fields).map_err(|_| KeyError::Decrypt)?);
    Ok(Sealed {
        v: 1,
        fields: fields.keys().cloned().collect(),
        ct: BASE64.encode(gcm_seal(dek, aad, &plaintext)?),
    })
}

/// Opens the sealed fields of a line.
///
/// # Errors
/// [`KeyError::Decrypt`] when the data does not authenticate or is malformed.
pub fn open_fields(
    dek: &[u8; 32],
    aad: &[u8],
    sealed: &Sealed,
) -> Result<Map<String, Value>, KeyError> {
    let blob = BASE64.decode(&sealed.ct).map_err(|_| KeyError::Decrypt)?;
    let plain = gcm_open(dek, aad, &blob)?;
    serde_json::from_slice(&plain).map_err(|_| KeyError::Decrypt)
}

/// The data key of a customer and what binds it, for opening a line of the source with `warehouse_id`.
pub(crate) fn line_aad(warehouse_id: &str, line: &ArchiveLine) -> Vec<u8> {
    pii_aad(warehouse_id, &line.customer_id, &line.object_type, &line.id)
}

/// What may be done with a customer's personal fields: they were erased (stand-ins keyed by the
/// tombstone's salt), the data key exists, or it is gone (stand-ins).
pub(crate) enum Access {
    /// The customer has a tombstone.
    Erased(Vec<u8>),
    /// The data key exists.
    Key(Zeroizing<[u8; 32]>),
    /// The key is gone.
    Gone,
}

// ---- the write hooks --------------------------------------------------------------------------

/// The hooks of the raw writer for D8 and D9: the tombstone check and the archive outbox.
#[derive(Clone)]
pub struct ArchiveHooks {
    keys: Arc<dyn KeyWrapper>,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for ArchiveHooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArchiveHooks").finish_non_exhaustive()
    }
}

/// Takes the shared lock that an erasure of the same customer waits for: a writer holds it until
/// its transaction ends, so the erasure's mutation sees every row a writer inserted before it
/// looked at the tombstone, and a writer that starts later sees the tombstone.
pub(crate) fn lock_name(source: Uuid, customer: &str) -> String {
    format!("revenue.erasure|{source}|{customer}")
}

async fn find_key(
    tx: &mut Tx,
    source: Uuid,
    customer: &str,
) -> Result<Option<(String, Vec<u8>)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT key_ref, wrapped_key FROM revenue.pii_key
         WHERE source_id = $1 AND stripe_customer_id = $2",
    )
    .bind(source)
    .bind(customer)
    .fetch_optional(&mut **tx)
    .await
}

impl ArchiveHooks {
    /// Hooks over the key wrapper; `clock` stamps the outbox rows.
    #[must_use]
    pub fn new(keys: Arc<dyn KeyWrapper>, clock: Arc<dyn Clock>) -> Self {
        Self { keys, clock }
    }

    async fn lock(
        tx: &mut Tx,
        source: Uuid,
        customers: &BTreeSet<String>,
    ) -> Result<(), WriteError> {
        for customer in customers {
            sqlx::query("SELECT pg_advisory_xact_lock_shared(hashtextextended($1, 0))")
                .bind(lock_name(source, customer))
                .execute(&mut **tx)
                .await
                .map_err(|e| io(&e))?;
        }
        Ok(())
    }

    async fn tombstones(
        tx: &mut Tx,
        source: Uuid,
        customers: &BTreeSet<String>,
    ) -> Result<HashMap<String, Vec<u8>>, WriteError> {
        let list: Vec<String> = customers.iter().cloned().collect();
        let rows: Vec<(String, Vec<u8>)> = sqlx::query_as(
            "SELECT stripe_customer_id, salt FROM revenue.privacy_tombstone
             WHERE source_id = $1 AND stripe_customer_id = ANY($2)",
        )
        .bind(source)
        .bind(&list)
        .fetch_all(&mut **tx)
        .await
        .map_err(|e| io(&e))?;
        Ok(rows.into_iter().collect())
    }

    /// The customer's data key, created on first use.
    async fn data_key(
        &self,
        tx: &mut Tx,
        source: Uuid,
        customer: &str,
    ) -> Result<Zeroizing<[u8; 32]>, WriteError> {
        let aad = key_aad(source, customer);
        if let Some((key_ref, blob)) = find_key(tx, source, customer).await.map_err(|e| io(&e))? {
            return self
                .keys
                .unwrap(&key_ref, &blob, &aad)
                .await
                .map_err(|e| io(&e));
        }
        let mut dek = Zeroizing::new([0u8; 32]);
        rand::fill(dek.as_mut_slice()).map_err(|_| io("random source"))?;
        let wrapped = self.keys.wrap(&dek, &aad).await.map_err(|e| io(&e))?;
        let inserted = sqlx::query(
            "INSERT INTO revenue.pii_key (source_id, stripe_customer_id, key_ref, wrapped_key, created_at)
             VALUES ($1, $2, $3, $4, $5) ON CONFLICT DO NOTHING",
        )
        .bind(source)
        .bind(customer)
        .bind(&wrapped.key_ref)
        .bind(&wrapped.blob)
        .bind(self.clock.now())
        .execute(&mut **tx)
        .await
        .map_err(|e| io(&e))?
        .rows_affected();
        if inserted == 1 {
            return Ok(dek);
        }
        let (key_ref, blob) = find_key(tx, source, customer)
            .await
            .map_err(|e| io(&e))?
            .ok_or_else(|| io("the data key vanished"))?;
        self.keys
            .unwrap(&key_ref, &blob, &aad)
            .await
            .map_err(|e| io(&e))
    }

    /// Splits `payload` of an `object_type` object of `customer` into the line's payload and its
    /// sealed fields; an erased customer's fields are pseudonymised instead.
    #[allow(clippy::too_many_arguments)]
    async fn split_for_line(
        &self,
        tx: &mut Tx,
        source: &SourceRef,
        table: Table,
        customer: &str,
        id: &str,
        payload: &mut Value,
        erased: Option<&Vec<u8>>,
        keys: &mut HashMap<String, Zeroizing<[u8; 32]>>,
    ) -> Result<Option<Sealed>, WriteError> {
        let fields = pii_fields(table);
        if fields.is_empty() {
            return Ok(None);
        }
        if let Some(salt) = erased {
            pii::scrub(payload, fields, salt);
            return Ok(None);
        }
        if customer.is_empty() {
            // No customer, no key: the archive keeps pseudonyms (the raw table keeps the object).
            pii::scrub(payload, fields, source.id.as_bytes());
            return Ok(None);
        }
        let moved = pii::split(payload, fields);
        if moved.is_empty() {
            return Ok(None);
        }
        if !keys.contains_key(customer) {
            let key = self.data_key(tx, source.id, customer).await?;
            keys.insert(customer.to_owned(), key);
        }
        let dek = &keys[customer];
        let aad = pii_aad(&source.key, customer, kind_of(table), id);
        seal_fields(dek, &aad, &moved).map(Some).map_err(|e| io(&e))
    }

    async fn append(
        &self,
        tx: &mut Tx,
        source: &SourceRef,
        batch: Option<Uuid>,
        lines: Vec<(&'static str, ArchiveLine)>,
    ) -> Result<(), WriteError> {
        if lines.is_empty() {
            return Ok(());
        }
        let ids: Vec<Uuid> = lines.iter().map(|_| Uuid::now_v7()).collect();
        let kinds: Vec<String> = lines.iter().map(|(k, _)| (*k).to_owned()).collect();
        let bodies: Vec<Value> = lines
            .iter()
            .map(|(_, l)| serde_json::to_value(l))
            .collect::<Result<_, _>>()
            .map_err(|e| io(&e))?;
        sqlx::query(
            "INSERT INTO revenue.archive_outbox (id, source_id, kind, line, created_at, batch_id)
             SELECT t.id, $2, t.kind, t.line, $5, $6 FROM unnest($1::uuid[], $3::text[], $4::jsonb[]) AS t(id, kind, line)",
        )
        .bind(&ids)
        .bind(source.id)
        .bind(&kinds)
        .bind(&bodies)
        .bind(self.clock.now())
        .bind(batch)
        .execute(&mut **tx)
        .await
        .map_err(|e| io(&e))?;
        Ok(())
    }
}

#[async_trait]
impl WriteHooks for ArchiveHooks {
    async fn before_write(
        &self,
        tx: &mut Tx,
        source: &SourceRef,
        batch: Uuid,
        rows: &mut Vec<RawRow>,
    ) -> Result<Vec<String>, WriteError> {
        let customers: BTreeSet<String> = rows
            .iter()
            .filter_map(|r| r.customer_id().map(str::to_owned))
            .collect();
        Self::lock(tx, source.id, &customers).await?;
        let erased = Self::tombstones(tx, source.id, &customers).await?;
        let mut keys: HashMap<String, Zeroizing<[u8; 32]>> = HashMap::new();
        let mut lines = Vec::new();
        for row in rows.iter_mut() {
            let table = row.table();
            let customer = row.customer_id().unwrap_or_default().to_owned();
            let salt = erased.get(&customer);
            let Ok(mut payload) = serde_json::from_str::<Value>(row.payload()) else {
                continue;
            };
            let replay = row.fetch_reason() == FetchReason::Replay.as_str();
            if salt.is_some() && !pii_fields(table).is_empty() {
                // The row itself is written pseudonymised, whatever the path.
                let mut hashed = payload.clone();
                if let Some(salt) = salt {
                    pii::scrub(&mut hashed, pii_fields(table), salt);
                }
                row.replace_payload(hashed.to_string());
            }
            if replay {
                // Already in the archive.
                continue;
            }
            let id = row.id().to_owned();
            let sealed = self
                .split_for_line(
                    tx,
                    source,
                    table,
                    &customer,
                    &id,
                    &mut payload,
                    salt,
                    &mut keys,
                )
                .await?;
            let mut meta = Map::new();
            if row.is_deleted() {
                meta.insert("deleted".to_owned(), json!(true));
            }
            if let Some((invoice, order)) = row.line_position() {
                meta.insert("invoice_id".to_owned(), json!(invoice));
                meta.insert("line_order".to_owned(), json!(order));
            }
            lines.push((
                kind_of(table),
                ArchiveLine {
                    fetched_at: row.fetched_at_ms(),
                    reason: row.fetch_reason().to_owned(),
                    event_id: row.event_id().to_owned(),
                    api_version: row.api_version().to_owned(),
                    object_type: kind_of(table).to_owned(),
                    id,
                    customer_id: customer,
                    payload,
                    pii: sealed,
                    meta,
                },
            ));
        }
        self.append(tx, source, Some(batch), lines).await?;
        // The customers this batch writes with personal fields in clear: an erasure waits for them.
        let clear: BTreeSet<String> = rows
            .iter()
            .filter(|r| !pii_fields(r.table()).is_empty())
            .filter_map(|r| r.customer_id())
            .filter(|c| !erased.contains_key(*c))
            .map(str::to_owned)
            .collect();
        Ok(clear.into_iter().collect())
    }

    async fn archive_event(
        &self,
        tx: &mut Tx,
        source: &SourceRef,
        event: &EventRecord<'_>,
    ) -> Result<(), WriteError> {
        let mut object = event.object.clone();
        let kind = object.get("object").and_then(Value::as_str).unwrap_or("");
        let table = table_of_object(kind);
        let customer = match kind {
            "customer" => object.get("id"),
            _ => object.get("customer"),
        }
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
        let customers: BTreeSet<String> = Some(customer.clone())
            .filter(|c| !c.is_empty())
            .into_iter()
            .collect();
        Self::lock(tx, source.id, &customers).await?;
        let erased = Self::tombstones(tx, source.id, &customers).await?;
        let mut keys = HashMap::new();
        let id = event.id.to_owned();
        let sealed = match table {
            Some(table) => {
                self.split_for_line(
                    tx,
                    source,
                    table,
                    &customer,
                    &id,
                    &mut object,
                    erased.get(&customer),
                    &mut keys,
                )
                .await?
            }
            None => None,
        };
        let line = ArchiveLine {
            fetched_at: event.received_ms,
            reason: event.via.to_owned(),
            event_id: id.clone(),
            api_version: event.api_version.to_owned(),
            object_type: "event".to_owned(),
            id,
            customer_id: customer,
            payload: json!({
                "id": event.id,
                "type": event.event_type,
                "created": event.created_secs,
                "data": {"object": object},
            }),
            pii: sealed,
            meta: Map::new(),
        };
        self.append(tx, source, None, vec![(EVENT_KIND, line)])
            .await
    }
}

// ---- reading lines back -----------------------------------------------------------------------

/// The key of an archive object.
#[must_use]
pub fn object_key(source: &str, at: Timestamp, kind: &str, batch: Uuid) -> String {
    let z = at.as_jiff().to_zoned(jiff::tz::TimeZone::UTC);
    format!(
        "stripe/{source}/{:04}/{:02}/{:02}/{:02}/{kind}-{batch}.ndjson.zst",
        z.year(),
        z.month(),
        z.day(),
        z.hour()
    )
}

/// The prefix of a source's objects.
#[must_use]
pub fn source_prefix(source: &str) -> String {
    format!("stripe/{source}/")
}

/// The first millisecond of the hour an object key names, and its kind.
#[must_use]
pub fn parse_object_key(key: &str) -> Option<(i64, String)> {
    let parts: Vec<&str> = key.rsplitn(6, '/').collect();
    // [file, hh, dd, mm, yyyy, rest]
    if parts.len() < 6 {
        return None;
    }
    let file = parts[0];
    let kind = file.split('-').next()?.to_owned();
    let hour: i8 = parts[1].parse().ok()?;
    let day: i8 = parts[2].parse().ok()?;
    let month: i8 = parts[3].parse().ok()?;
    let year: i16 = parts[4].parse().ok()?;
    let start = jiff::civil::DateTime::new(year, month, day, hour, 0, 0, 0)
        .ok()?
        .to_zoned(jiff::tz::TimeZone::UTC)
        .ok()?
        .timestamp();
    Some((start.as_millisecond(), kind))
}

/// Reads an archive object's lines.
///
/// # Errors
/// [`ArchiveError`] from the store; a corrupt object is `Unavailable`.
pub async fn read_object(
    archive: &dyn RawArchive,
    key: &str,
) -> Result<Vec<ArchiveLine>, ArchiveError> {
    let bytes = archive.get(key).await?;
    let plain = zstd::stream::decode_all(bytes.as_slice())
        .map_err(|e| ArchiveError::Unavailable(format!("{key}: {e}")))?;
    plain
        .split(|b| *b == b'\n')
        .filter(|l| !l.is_empty())
        .map(|l| {
            serde_json::from_slice::<ArchiveLine>(l)
                .map_err(|e| ArchiveError::Unavailable(format!("{key}: {e}")))
        })
        .collect()
}

/// The raw row of a line, with the personal fields as `payload` now holds them.
///
/// # Errors
/// [`ColumnsError`] for an event line, an unknown kind or a payload that is not an object.
pub fn row_of_line(source_key: &str, line: &ArchiveLine) -> Result<RawRow, ColumnsError> {
    let table = table_of_kind(&line.object_type).ok_or(ColumnsError)?;
    // A replay is marked as one; the original reason stays in the archive.
    let prov = Provenance {
        fetched_at_ms: line.fetched_at,
        reason: FetchReason::Replay,
        event_id: line.event_id.clone(),
        api_version: line.api_version.clone(),
    };
    let payload = line.payload.to_string();
    if table == Table::InvoiceLines {
        let invoice = line
            .meta
            .get("invoice_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let order = line
            .meta
            .get("line_order")
            .and_then(Value::as_u64)
            .and_then(|o| u32::try_from(o).ok())
            .unwrap_or(0);
        return invoice_line(
            source_key,
            &payload,
            invoice,
            &line.customer_id,
            order,
            &prov,
        );
    }
    let deleted = line.meta.get("deleted").and_then(Value::as_bool) == Some(true);
    extract(table, source_key, &payload, &prov, deleted)
}

// ---- the flush --------------------------------------------------------------------------------

/// The schedule of the flush: every minute.
#[must_use]
pub fn archive_flush_schedule() -> StaticSchedule {
    StaticSchedule {
        name: ARCHIVE_FLUSH,
        cron: "* * * * *",
        timezone: "UTC",
        kind: ARCHIVE_FLUSH,
        args: json!({}),
        queue: None,
        misfire: Misfire::Skip,
        overlap: Overlap::Skip,
    }
}

/// The job spec and handler of `revenue.archive_flush`.
#[must_use]
pub fn archive_flush_job(deps: RevenueDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: ARCHIVE_FLUSH,
            queue: "sync",
            max_attempts: 3,
            timeout: Duration::from_secs(5 * 60),
            critical: false,
        },
        Arc::new(Flush {
            service: crate::service(deps),
        }),
    )
}

struct Flush {
    service: Service,
}

impl JobHandler for Flush {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let cx = Ctx::system("revenue.archive", self.service.deps.clock.clone());
            if !self.service.enabled(&cx) {
                return Ok(());
            }
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = self.service.flush_run(&cx, FlushTiming::default()) => match result {
                    Ok(_) => Ok(()),
                    // The purge fence is set (PL7 Revenue): the job ends, it does not retry.
                    Err(FlushError::Disabled) => Err(JobError::Cancelled),
                    Err(e) => Err(JobError::retryable(format!("the archive flush failed ({e})"))),
                },
            }
        })
    }
}

/// Timings of one flush run (tests shorten them).
#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub struct FlushTiming {
    /// How long after the run started a group's upload may still start.
    pub budget: Duration,
    /// The lease of a claim, renewed while a `put` is pending.
    pub lease: Duration,
    /// How often an upload task renews the lease.
    pub renew_every: Duration,
    /// The first wait before a failed put, a delete or a database step is tried again; it doubles
    /// up to `retry_max`.
    pub retry_min: Duration,
    /// The longest wait between two tries.
    pub retry_max: Duration,
    /// Whether an upload runs in a task that outlives a cancelled run (the default). `false` runs
    /// it inline in the run's future, so aborting the run stops the put and the renewals together
    /// (a crash, for tests).
    pub detach: bool,
}

impl Default for FlushTiming {
    fn default() -> Self {
        Self {
            budget: Duration::from_secs(120),
            lease: Duration::from_secs(180),
            renew_every: Duration::from_secs(20),
            retry_min: Duration::from_secs(1),
            retry_max: Duration::from_secs(30),
            detach: true,
        }
    }
}

impl Service {
    /// Writes the queued lines to the archive, one object per source, kind and hour of the
    /// queueing, and deletes them. Returns the lines written. The run claims its lines in a short
    /// transaction (`revenue.archive_flush`, `archive_claim.rs`), puts the objects with no
    /// transaction open and acknowledges in a second one; two runs at once never take the same
    /// line, and a run that died is recovered once its lease ends, writing the same keys again.
    ///
    /// # Errors
    /// A message when the store or the archive fails (the claim stays and is recovered later),
    /// or when the plugin is being purged.
    pub async fn flush_archive(&self, cx: &Ctx) -> Result<usize, String> {
        self.flush_archive_with(cx, FlushTiming::default()).await
    }

    /// [`flush_archive`](Self::flush_archive) with explicit timings.
    ///
    /// # Errors
    /// As [`flush_archive`](Self::flush_archive).
    #[doc(hidden)]
    pub async fn flush_archive_with(&self, cx: &Ctx, timing: FlushTiming) -> Result<usize, String> {
        self.flush_run(cx, timing).await.map_err(|e| e.to_string())
    }
}

/// The move's key probe (OV4f plan D5): reads one `revenue.pii_key` row and unwraps it with the
/// key wrapper this instance was built with. `Empty` when no customer has a data key; `Failed`
/// (naming the store, never a value) when there is a row and the master key is missing or does not
/// open it.
///
/// # Errors
/// A database failure.
pub async fn probe_pii_key(
    db: &wrapt_db::Db,
    cx: &Ctx,
    keys: &dyn KeyWrapper,
) -> Result<wrapt_core::KeyProbe, wrapt_db::DbError> {
    use wrapt_core::KeyProbe;
    let mut tx = Tx::begin(db, crate::SCHEMA, cx).await?;
    let row: Option<(Uuid, String, String, Vec<u8>)> = sqlx::query_as(
        "SELECT source_id, stripe_customer_id, key_ref, wrapped_key FROM revenue.pii_key
         ORDER BY created_at, source_id, stripe_customer_id LIMIT 1",
    )
    .fetch_optional(&mut *tx)
    .await?;
    tx.rollback().await?;
    let Some((source, customer, key_ref, blob)) = row else {
        return Ok(KeyProbe::Empty);
    };
    Ok(
        match keys
            .unwrap(&key_ref, &blob, &key_aad(source, &customer))
            .await
        {
            Ok(_) => KeyProbe::Ok,
            Err(KeyError::Unavailable(_)) => KeyProbe::Failed(
                "revenue.pii_key has rows but the archive master key is not configured".to_owned(),
            ),
            Err(_) => KeyProbe::Failed(
                "revenue.pii_key cannot be opened with the configured master key".to_owned(),
            ),
        },
    )
}

#[cfg(test)]
mod legacy_pins {
    use super::*;

    /// ADR-0113 keep-list: archived customer fields are sealed with this associated data.
    #[test]
    fn the_archive_associated_data_is_the_pre_rename_text() {
        let source = Uuid::nil();
        assert_eq!(
            pii_aad("s1", "cus_1", "customers", "cus_1"),
            b"harness.revenue.pii|s1|cus_1|customers|cus_1".to_vec()
        );
        assert_eq!(
            key_aad(source, "cus_1"),
            format!("harness.revenue.pii_key|{source}|cus_1").into_bytes()
        );
    }
}

#[cfg(test)]
mod probe_tests {
    use super::*;
    use wrapt_core::KeyProbe;
    use wrapt_testkit::{TestDb, manual_clock, system_ctx};

    /// Inserts one wrapped key the way the archive writes it, without the source row (foreign
    /// keys are off for the connection).
    async fn write_key(test: &TestDb, wrapper: &LocalKeyWrapper) {
        let source = Uuid::now_v7();
        let wrapped = wrapper
            .wrap(&[7_u8; 32], &key_aad(source, "cus_move"))
            .await
            .unwrap();
        let mut conn = test.admin().acquire().await.unwrap();
        sqlx::query("SET session_replication_role = replica")
            .execute(&mut *conn)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO revenue.pii_key (source_id, stripe_customer_id, key_ref, wrapped_key, created_at)
             VALUES ($1, 'cus_move', $2, $3, now())",
        )
        .bind(source)
        .bind(&wrapped.key_ref)
        .bind(&wrapped.blob)
        .execute(&mut *conn)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn the_pii_key_probe_reads_a_row_the_module_wrote() {
        let test = TestDb::new().await.unwrap();
        let cx = system_ctx(manual_clock());
        let right = LocalKeyWrapper::new([3_u8; 32]);
        assert_eq!(
            probe_pii_key(test.db(), &cx, &right).await.unwrap(),
            KeyProbe::Empty
        );
        write_key(&test, &right).await;
        assert_eq!(
            probe_pii_key(test.db(), &cx, &right).await.unwrap(),
            KeyProbe::Ok
        );
        let wrong = LocalKeyWrapper::new([4_u8; 32]);
        assert!(matches!(
            probe_pii_key(test.db(), &cx, &wrong).await.unwrap(),
            KeyProbe::Failed(reason) if reason.contains("revenue.pii_key")
        ));
        match probe_pii_key(test.db(), &cx, &NoKeyWrapper).await.unwrap() {
            KeyProbe::Failed(reason) => assert!(reason.contains("not configured"), "{reason}"),
            other => panic!("{other:?}"),
        }
    }
}
