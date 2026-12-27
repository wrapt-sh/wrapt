//! Compiling and publishing payloads (plan D10, D11): `payload_changed` recompiles the payload
//! of every affected SDK client in the writing transaction, versions it when the body changed
//! and enqueues its publication; the `ab.publish_payload` job writes the objects; the readers
//! serve the stored rows.

use std::collections::BTreeMap;
use std::time::Duration;

use bytes::Bytes;
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::Row as _;
use tokio::time::Instant;
use uuid::Uuid;
use wrapt_ab_api::AbError;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_db::lease::{AdvisoryKey, CompatLock, Renewal};
use wrapt_jobs::JobDraft;

use super::payload::{
    ArmInput, ClientKind, CompileInput, ExperimentInput, FlagInput, NamespaceInput, RuleInput,
    compile,
};
use crate::jobs::PUBLISH_PAYLOAD;
use crate::payload_store::{IMMUTABLE_CACHE_CONTROL, LATEST_CACHE_CONTROL};
use crate::service::{Service, unavailable};

/// Timing of a publication claim (plan D5, D7). The defaults are the production values; tests
/// shorten them through [`crate::testing`].
#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub struct PublishTiming {
    /// Claim lease.
    pub lease: std::time::Duration,
    /// Renewal interval.
    pub renew_every: std::time::Duration,
    /// Holder deadline margin.
    pub grace: std::time::Duration,
    /// How long an expired claim still counts as live: its holder may have a put in flight.
    pub quarantine: std::time::Duration,
}

impl Default for PublishTiming {
    fn default() -> Self {
        Self {
            lease: std::time::Duration::from_secs(120),
            renew_every: std::time::Duration::from_secs(20),
            grace: std::time::Duration::from_secs(30),
            quarantine: QUARANTINE,
        }
    }
}

/// The production quarantine of an expired claim: far above the store operation timeout (120 s),
/// so a put its holder sent before the claim expired has ended by then.
pub(crate) const QUARANTINE: Duration = Duration::from_secs(15 * 60);

/// How a publication run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Publication {
    /// Published, or nothing to publish.
    Done,
    /// Another publisher of the client is live: the job waits, without using an attempt.
    Busy,
}

/// What a claim transaction read: the claim's holder and the version to write.
struct Claim {
    holder: Uuid,
    client_id: Uuid,
    version: i64,
    bytes: Bytes,
}

/// The outcome of a claim transaction.
enum Claimed {
    /// Nothing to publish.
    Nothing,
    /// A live claim of another holder.
    Busy,
    /// This run holds the claim.
    Mine(Claim),
}

/// An arm row: key, flag value, weight, control.
type ArmRow = (String, Option<Value>, f64, bool);

/// An active SDK client.
struct Client {
    id: Uuid,
    client_key: String,
    property_id: i64,
    environment: String,
    kind: ClientKind,
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// The SHA-256 of the body without its `payload_version`: the version must not by itself make a
/// payload look changed.
fn content_hash(body: &Value) -> Result<String, AbError> {
    let mut copy = body.clone();
    if let Some(o) = copy.as_object_mut() {
        o.remove("payload_version");
    }
    let bytes = serde_json::to_vec(&copy).map_err(unavailable)?;
    Ok(hex(&Sha256::digest(bytes)))
}

/// The bytes a payload is served and published as. Object keys are sorted (`serde_json` without
/// `preserve_order`), so the bytes do not depend on how the database stored the document.
pub(crate) fn serialize(body: &Value) -> Result<Vec<u8>, AbError> {
    serde_json::to_vec(body).map_err(unavailable)
}

/// The strong ETag value (without quotes): the first 32 hex digits of the body's SHA-256.
pub(crate) fn etag_of(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))[..32].to_owned()
}

/// A payload as stored.
#[derive(Debug, Clone)]
pub(crate) struct StoredPayload {
    pub(crate) bytes: Bytes,
    pub(crate) etag: String,
}

impl Service {
    /// Recompiles the payloads of the affected SDK clients in the caller's transaction:
    /// `property_id` is the property whose payloads may change, `None` for every property. A
    /// payload whose body (leaving its version out) is unchanged gets no new version; a changed
    /// one gets `version + 1` and one `ab.publish_payload` job.
    pub(crate) async fn payload_changed(
        &self,
        tx: &mut Tx,
        property_id: Option<i64>,
    ) -> Result<(), AbError> {
        // The client rows are locked so that two writers cannot both take the next version.
        let rows = sqlx::query(
            "SELECT id, client_key, property_id, environment, kind FROM experiments.sdk_client
             WHERE revoked_at IS NULL AND ($1::bigint IS NULL OR property_id = $1)
             ORDER BY created_at, client_key FOR UPDATE",
        )
        .bind(property_id)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
        for r in &rows {
            let kind: String = r.try_get("kind").map_err(unavailable)?;
            let client = Client {
                id: r.try_get("id").map_err(unavailable)?,
                client_key: r.try_get("client_key").map_err(unavailable)?,
                property_id: r.try_get("property_id").map_err(unavailable)?,
                environment: r.try_get("environment").map_err(unavailable)?,
                kind: if kind == "browser" {
                    ClientKind::Browser
                } else {
                    ClientKind::Server
                },
            };
            self.compile_client(tx, &client).await?;
        }
        Ok(())
    }

    async fn compile_client(&self, tx: &mut Tx, client: &Client) -> Result<(), AbError> {
        let latest: Option<(i64, String)> = sqlx::query_as(
            "SELECT version, sha256 FROM experiments.payload WHERE client_id = $1
             ORDER BY version DESC LIMIT 1",
        )
        .bind(client.id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?;
        let version = latest.as_ref().map_or(1, |(v, _)| v + 1);
        let input = self.compile_input(tx, client, version).await?;
        let body = compile(&input);
        let sha256 = content_hash(&body)?;
        if latest.is_some_and(|(_, previous)| previous == sha256) {
            return Ok(());
        }
        let bytes = serialize(&body)?;
        sqlx::query(
            "INSERT INTO experiments.payload (client_id, version, body, etag, sha256, created_at)
             VALUES ($1, $2, $3, $4, $5, now())",
        )
        .bind(client.id)
        .bind(version)
        .bind(&body)
        .bind(etag_of(&bytes))
        .bind(&sha256)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
        // One job per version: a job that is already running has read an older version, and a
        // job keyed by the client alone would swallow this one.
        let jobs = self
            .deps
            .jobs
            .get()
            .ok_or_else(|| unavailable("the jobs registry is not bound"))?;
        jobs.enqueue(
            tx,
            JobDraft::new(
                PUBLISH_PAYLOAD,
                &serde_json::json!({"client_key": client.client_key, "version": version}),
            )
            .unique_key(&format!("ab-publish:{}:{version}", client.client_key)),
        )
        .await
        .map_err(unavailable)?;
        Ok(())
    }

    /// Reads everything the client's payload is compiled from.
    #[allow(clippy::too_many_lines)]
    async fn compile_input(
        &self,
        tx: &mut Tx,
        client: &Client,
        version: i64,
    ) -> Result<CompileInput, AbError> {
        // A client's payload carries only the flags and experiments of its property's project
        // (ADR-0112). The property DTO keeps an optional project; the column is NOT NULL.
        let default_project = wrapt_projects_api::DEFAULT_PROJECT_ID;
        let project = self
            .deps
            .properties
            .get(
                &Ctx::system("ab.publish", self.deps.clock.clone()),
                &client.property_id.to_string(),
            )
            .await?
            .and_then(|p| p.project_id)
            .unwrap_or(default_project);
        let flag_rows = sqlx::query(
            "SELECT f.id, f.key, f.default_value, f.browser_visible,
                    (e.killed_at IS NOT NULL) AS killed, e.kill_value
             FROM experiments.flag f
             LEFT JOIN experiments.flag_environment e
                    ON e.flag_id = f.id AND e.environment = $1
             WHERE f.state = 'active' AND f.deleted_at IS NULL
               AND f.project_id = $2
             ORDER BY f.key",
        )
        .bind(&client.environment)
        .bind(project)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;

        let experiment_rows = sqlx::query(
            "SELECT x.id, x.number, x.unit_type, x.phase, x.salt, x.coverage::float8 AS coverage,
                    x.sticky_bucketing, COALESCE(x.condition, a.condition) AS condition,
                    l.key AS layer_key, x.layer_start::float8 AS layer_start,
                    x.layer_end::float8 AS layer_end
             FROM experiments.experiment x
             LEFT JOIN experiments.audience a ON a.id = x.audience_id
             LEFT JOIN experiments.layer l ON l.id = x.layer_id
             WHERE x.status = 'running' AND x.deleted_at IS NULL AND x.environment = $1
               AND x.salt IS NOT NULL AND x.phase >= 1
               AND (x.property_id IS NULL OR x.property_id = $2)
               AND x.project_id = $3",
        )
        .bind(&client.environment)
        .bind(client.property_id)
        .bind(project)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
        let ids: Vec<Uuid> = experiment_rows
            .iter()
            .map(|r| r.try_get("id").map_err(unavailable))
            .collect::<Result<_, _>>()?;
        let variant_rows = sqlx::query(
            "SELECT experiment_id, key, flag_value, weight::float8 AS weight, is_control
             FROM experiments.variant WHERE experiment_id = ANY($1)
             ORDER BY experiment_id, idx",
        )
        .bind(&ids)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
        let mut arms: BTreeMap<Uuid, Vec<ArmRow>> = BTreeMap::new();
        for v in &variant_rows {
            arms.entry(v.try_get("experiment_id").map_err(unavailable)?)
                .or_default()
                .push((
                    v.try_get("key").map_err(unavailable)?,
                    v.try_get("flag_value").map_err(unavailable)?,
                    v.try_get("weight").map_err(unavailable)?,
                    v.try_get("is_control").map_err(unavailable)?,
                ));
        }

        let rule_rows = sqlx::query(
            "SELECT flag_id, kind, condition, value, coverage::float8 AS coverage, experiment_id
             FROM experiments.flag_rule WHERE environment = $1 ORDER BY flag_id, position",
        )
        .bind(&client.environment)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
        let mut rules: BTreeMap<Uuid, Vec<&sqlx::postgres::PgRow>> = BTreeMap::new();
        for r in &rule_rows {
            rules
                .entry(r.try_get("flag_id").map_err(unavailable)?)
                .or_default()
                .push(r);
        }

        let mut flags = Vec::new();
        for f in &flag_rows {
            let id: Uuid = f.try_get("id").map_err(unavailable)?;
            let default_value: Value = f.try_get("default_value").map_err(unavailable)?;
            let killed: bool = f.try_get("killed").map_err(unavailable)?;
            let kill_value: Option<Value> = f.try_get("kill_value").map_err(unavailable)?;
            let mut inputs = Vec::new();
            for r in rules.get(&id).map_or(&[][..], Vec::as_slice) {
                let kind: String = r.try_get("kind").map_err(unavailable)?;
                let condition: Option<Value> = r.try_get("condition").map_err(unavailable)?;
                let value: Option<Value> = r.try_get("value").map_err(unavailable)?;
                let coverage: Option<f64> = r.try_get("coverage").map_err(unavailable)?;
                let experiment: Option<Uuid> = r.try_get("experiment_id").map_err(unavailable)?;
                match kind.as_str() {
                    "force" => inputs.push(RuleInput::Force {
                        condition,
                        value: value.unwrap_or_else(|| default_value.clone()),
                    }),
                    "rollout" => inputs.push(RuleInput::Rollout {
                        condition,
                        value: value.unwrap_or_else(|| default_value.clone()),
                        coverage: coverage.unwrap_or(0.0),
                    }),
                    _ => {
                        let Some(experiment) = experiment else {
                            continue;
                        };
                        let Some(x) = experiment_rows
                            .iter()
                            .find(|x| x.try_get::<Uuid, _>("id").ok() == Some(experiment))
                        else {
                            // Not running (any more) or another property's: no rule.
                            continue;
                        };
                        let Some(variants) = arms.get(&experiment) else {
                            continue;
                        };
                        let number: i64 = x.try_get("number").map_err(unavailable)?;
                        let layer_key: Option<String> =
                            x.try_get("layer_key").map_err(unavailable)?;
                        let start: Option<f64> = x.try_get("layer_start").map_err(unavailable)?;
                        let end: Option<f64> = x.try_get("layer_end").map_err(unavailable)?;
                        inputs.push(RuleInput::Experiment(Box::new(ExperimentInput {
                            key: format!("AB-{number}"),
                            id: experiment,
                            unit_type: x.try_get("unit_type").map_err(unavailable)?,
                            phase: x.try_get("phase").map_err(unavailable)?,
                            salt: x.try_get::<String, _>("salt").map_err(unavailable)?,
                            arms: variants
                                .iter()
                                .map(|(key, value, weight, is_control)| ArmInput {
                                    key: key.clone(),
                                    value: value.clone().unwrap_or_else(|| default_value.clone()),
                                    weight: *weight,
                                    is_control: *is_control,
                                })
                                .collect(),
                            coverage: x.try_get("coverage").map_err(unavailable)?,
                            condition: x.try_get("condition").map_err(unavailable)?,
                            namespace: match (layer_key, start, end) {
                                (Some(layer_key), Some(start), Some(end)) => Some(NamespaceInput {
                                    layer_key,
                                    start,
                                    end,
                                }),
                                _ => None,
                            },
                            sticky_bucketing: x.try_get("sticky_bucketing").map_err(unavailable)?,
                        })));
                    }
                }
            }
            flags.push(FlagInput {
                key: f.try_get("key").map_err(unavailable)?,
                browser_visible: f.try_get("browser_visible").map_err(unavailable)?,
                kill: killed.then(|| kill_value.unwrap_or_else(|| default_value.clone())),
                default_value,
                rules: inputs,
            });
        }
        Ok(CompileInput {
            client_key: client.client_key.clone(),
            kind: client.kind,
            payload_version: version,
            flags,
        })
    }

    /// The `ab.publish_payload` job: writes the client's newest payload at its immutable key and
    /// then at the latest key, and marks it published. A job for an older version publishes the
    /// newest; one for a revoked client, or for a payload already published, does nothing.
    ///
    /// No transaction is open while the objects are written (plan D5): the cross-release advisory
    /// lock is taken first, a short transaction commits a claim with a lease, the puts run in a
    /// task that finishes even when this future is dropped and renews the lease, and a second
    /// short transaction completes. `Busy` while another publisher of the client is live.
    pub(crate) async fn run_publish_payload(
        &self,
        cx: &Ctx,
        client_key: &str,
        republish: bool,
    ) -> Result<Publication, AbError> {
        self.run_publish_payload_with(cx, client_key, republish, PublishTiming::default())
            .await
    }

    pub(crate) async fn run_publish_payload_with(
        &self,
        cx: &Ctx,
        client_key: &str,
        republish: bool,
        timing: PublishTiming,
    ) -> Result<Publication, AbError> {
        // The cross-release fence: an older release holds this key with a transaction-level
        // advisory lock across its puts; the two kinds of lock on one key exclude each other.
        let mut tx = self.begin(cx).await?;
        let key: i64 = sqlx::query_scalar("SELECT hashtextextended('ab-publish:' || $1, 0)")
            .bind(client_key)
            .fetch_one(&mut *tx)
            .await
            .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        let Some(lock) = CompatLock::try_acquire(&self.deps.db, AdvisoryKey::One(key))
            .await
            .map_err(unavailable)?
        else {
            return Ok(Publication::Busy);
        };
        let claimed_at = Instant::now();
        let claim = match self
            .claim_publication(cx, client_key, republish, timing)
            .await
        {
            Ok(Claimed::Mine(claim)) => claim,
            Ok(Claimed::Nothing) => {
                lock.release().await;
                return Ok(Publication::Done);
            }
            Ok(Claimed::Busy) => {
                lock.release().await;
                return Ok(Publication::Busy);
            }
            Err(e) => {
                lock.release().await;
                return Err(e);
            }
        };
        // The work finishes even when this future is dropped: the task is detached and only
        // awaited here. It owns the advisory lock until the completion has committed.
        let (svc, cx, key) = (self.clone(), cx.clone(), client_key.to_owned());
        tokio::spawn(async move {
            svc.publish_work(&cx, &key, claim, lock, claimed_at, timing)
                .await
        })
        .await
        .map_err(|e| unavailable(format!("the publication task failed: {e}")))?
    }

    /// The claim transaction.
    async fn claim_publication(
        &self,
        cx: &Ctx,
        client_key: &str,
        republish: bool,
        timing: PublishTiming,
    ) -> Result<Claimed, AbError> {
        let (lease, quarantine) = (timing.lease, timing.quarantine.as_secs_f64());
        let mut tx = self.begin_write(cx).await?;
        // An expired claim counts as live for the quarantine: its holder may have a put in
        // flight that a successor's writes must not race.
        let live: Option<bool> = sqlx::query_scalar(
            "SELECT lease_until + make_interval(secs => $2) > clock_timestamp()
             FROM experiments.publish_claim WHERE client_key = $1 FOR UPDATE",
        )
        .bind(client_key)
        .bind(quarantine)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        if live == Some(true) {
            tx.rollback().await.map_err(unavailable)?;
            return Ok(Claimed::Busy);
        }
        let row = sqlx::query(
            "SELECT p.client_id, p.version, p.body, p.published_at
             FROM experiments.payload p JOIN experiments.sdk_client c ON c.id = p.client_id
             WHERE c.client_key = $1 AND c.revoked_at IS NULL
             ORDER BY p.version DESC LIMIT 1",
        )
        .bind(client_key)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        let published = match &row {
            Some(r) => r
                .try_get::<Option<wrapt_core::Timestamp>, _>("published_at")
                .map_err(unavailable)?
                .is_some(),
            None => true,
        };
        // A republication (the repair of a lost holder) proceeds even when the newest payload is
        // already published.
        let Some(row) = row.filter(|_| republish || !published) else {
            // Nothing to publish: a stale (expired) claim of a dead holder goes with it.
            sqlx::query("DELETE FROM experiments.publish_claim WHERE client_key = $1")
                .bind(client_key)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
            tx.commit().await.map_err(unavailable)?;
            return Ok(Claimed::Nothing);
        };
        let client_id: Uuid = row.try_get("client_id").map_err(unavailable)?;
        let version: i64 = row.try_get("version").map_err(unavailable)?;
        let body: Value = row.try_get("body").map_err(unavailable)?;
        let bytes = Bytes::from(serialize(&body)?);
        let holder = Uuid::now_v7();
        // A concurrent claimer that inserted first leaves a live row: the conflict update then
        // matches nothing.
        let taken = sqlx::query(
            "INSERT INTO experiments.publish_claim AS c
                 (client_key, holder, version, claimed_at, lease_until)
             VALUES ($1, $2, $3, clock_timestamp(),
                     clock_timestamp() + make_interval(secs => $4))
             ON CONFLICT (client_key) DO UPDATE
                 SET holder = EXCLUDED.holder, version = EXCLUDED.version,
                     claimed_at = EXCLUDED.claimed_at, lease_until = EXCLUDED.lease_until
                 WHERE c.lease_until + make_interval(secs => $5) <= clock_timestamp()",
        )
        .bind(client_key)
        .bind(holder)
        .bind(version)
        .bind(lease.as_secs_f64())
        .bind(quarantine)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        if taken.rows_affected() != 1 {
            tx.rollback().await.map_err(unavailable)?;
            return Ok(Claimed::Busy);
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(Claimed::Mine(Claim {
            holder,
            client_id,
            version,
            bytes,
        }))
    }

    /// The puts and the completion, with no transaction open during the puts. A put error leaves
    /// the claim (it expires and the job retries).
    async fn publish_work(
        &self,
        cx: &Ctx,
        client_key: &str,
        claim: Claim,
        lock: CompatLock,
        claimed_at: Instant,
        timing: PublishTiming,
    ) -> Result<Publication, AbError> {
        let renewal = {
            let (svc, cx, key) = (self.clone(), cx.clone(), client_key.to_owned());
            let (holder, lease) = (claim.holder, timing.lease);
            Renewal::start(
                claimed_at,
                timing.lease,
                timing.grace,
                timing.renew_every,
                move || {
                    let (svc, cx, key) = (svc.clone(), cx.clone(), key.clone());
                    Box::pin(async move {
                        svc.renew_claim(&cx, &key, holder, lease)
                            .await
                            .map_err(|e| e.to_string())
                    })
                },
            )
        };
        let objects = [
            (
                format!("flags/v1/{client_key}/{}.json", claim.version),
                IMMUTABLE_CACHE_CONTROL,
            ),
            (format!("flags/v1/{client_key}.json"), LATEST_CACHE_CONTROL),
        ];
        for (object, cache_control) in objects {
            if renewal.is_lost() {
                // The lease may be taken over: write nothing more and leave the claim.
                return Err(unavailable("the publication claim was lost"));
            }
            self.deps
                .payloads
                .put(&object, claim.bytes.clone(), cache_control)
                .await?;
        }
        let done = self.complete_publication(cx, client_key, &claim).await;
        drop(renewal);
        lock.release().await;
        done.map(|()| Publication::Done)
    }

    /// The completion transaction: ends the claim and marks the version published. A claim that
    /// was taken over after an expiry is gone: the newest version is published again by a new
    /// job. It does not read the purge fence: a purge waits for the claim, not for this.
    async fn complete_publication(
        &self,
        cx: &Ctx,
        client_key: &str,
        claim: &Claim,
    ) -> Result<(), AbError> {
        let mut tx = self.begin(cx).await?;
        let ended = sqlx::query(
            "DELETE FROM experiments.publish_claim WHERE client_key = $1 AND holder = $2",
        )
        .bind(client_key)
        .bind(claim.holder)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        if ended.rows_affected() == 0 {
            let jobs = self
                .deps
                .jobs
                .get()
                .ok_or_else(|| unavailable("the jobs registry is not bound"))?;
            // A key of its own: the running job holds the per-version key until it ends.
            jobs.enqueue(
                &mut tx,
                JobDraft::new(
                    PUBLISH_PAYLOAD,
                    &serde_json::json!({"client_key": client_key, "version": claim.version, "republish": true}),
                )
                .unique_key(&format!("ab-publish:{client_key}:retake")),
            )
            .await
            .map_err(unavailable)?;
        } else {
            sqlx::query(
                "UPDATE experiments.payload SET published_at = $3
                 WHERE client_id = $1 AND version = $2 AND published_at IS NULL",
            )
            .bind(claim.client_id)
            .bind(claim.version)
            .bind(cx.now())
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
        }
        tx.commit().await.map_err(unavailable)
    }

    /// Extends the claim's lease while it is held and unexpired.
    async fn renew_claim(
        &self,
        cx: &Ctx,
        client_key: &str,
        holder: Uuid,
        lease: Duration,
    ) -> Result<bool, AbError> {
        let mut tx = self.begin(cx).await?;
        let renewed = sqlx::query(
            "UPDATE experiments.publish_claim
             SET lease_until = clock_timestamp() + make_interval(secs => $3)
             WHERE client_key = $1 AND holder = $2 AND lease_until > clock_timestamp()",
        )
        .bind(client_key)
        .bind(holder)
        .bind(lease.as_secs_f64())
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        Ok(renewed.rows_affected() == 1)
    }

    /// The stored payload of an active client: the latest, or one version. `None` for an unknown
    /// or revoked client or an unknown version. Used by the public route and the admin read.
    pub(crate) async fn stored_payload(
        &self,
        cx: &Ctx,
        client_key: &str,
        version: Option<i64>,
    ) -> Result<Option<StoredPayload>, AbError> {
        let mut tx = self.begin(cx).await?;
        let row = sqlx::query(
            "SELECT p.body, p.etag
             FROM experiments.payload p JOIN experiments.sdk_client c ON c.id = p.client_id
             WHERE c.client_key = $1 AND c.revoked_at IS NULL
               AND ($2::bigint IS NULL OR p.version = $2)
             ORDER BY p.version DESC LIMIT 1",
        )
        .bind(client_key)
        .bind(version)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        let Some(row) = row else {
            return Ok(None);
        };
        let body: Value = row.try_get("body").map_err(unavailable)?;
        Ok(Some(StoredPayload {
            bytes: Bytes::from(serialize(&body)?),
            etag: row.try_get("etag").map_err(unavailable)?,
        }))
    }
}
