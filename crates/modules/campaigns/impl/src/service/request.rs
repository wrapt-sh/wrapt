//! Durable idempotency and the rate limit of the agent write tools (plan amendment A7, owner
//! rule: 30 agent writes per minute per agent source).
//!
//! [`Service::guarded`] runs one tool call: it takes the caller's key lock, returns the stored
//! result of an earlier identical request, refuses the same key with other arguments, admits the
//! write by the per-source limit, runs the effect and records the result. A write whose effect is
//! one Campaigns transaction records its row **inside** that transaction ([`Service::record_effect`]
//! reads the request from a task-local), so a crash after the commit and before the answer is
//! replayed, not repeated. A proposal or a write through Tasks is recorded right after; its
//! downstream idempotency (the C8 key, the Tasks key) derives from the same request.

use std::future::Future;

use serde_json::Value;
use sqlx::PgConnection;
use wrapt_campaigns_api::{AgentEngagedV1, CampaignsError};
use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;

use super::{Failure, Service, unavailable};
use crate::agent::Caller;
use crate::events::facets;
use crate::repo;

/// The most agent writes one source makes in a minute.
pub(crate) const MAX_WRITES_PER_MINUTE: i64 = 30;

/// One tool call's identity: who, which key, which tool and the canonical arguments.
#[derive(Debug, Clone)]
pub(crate) struct Request {
    actor: String,
    key: String,
    tool: &'static str,
    json: String,
    prefix: String,
    /// The reported confidence, passed on to a proposal.
    pub(crate) confidence: Option<f64>,
    /// The agent's stated reason, passed on to a proposal as its rationale.
    pub(crate) reason: Option<String>,
    /// A stable token derived from the actor and the key, for downstream idempotency keys.
    derived: String,
}

tokio::task_local! {
    static CURRENT: Request;
}

impl Request {
    /// The request of `tool` with `args` (everything the agent sent except `idempotency_key`).
    pub(crate) fn new(
        cx: &Ctx,
        tool: &'static str,
        key: &str,
        args: &Value,
        confidence: Option<f64>,
        reason: Option<String>,
    ) -> Result<Self, CampaignsError> {
        let json = serde_json::to_string(&(tool, args)).map_err(unavailable)?;
        let actor = Caller::actor_key(cx);
        // A source's writes are counted by the reference prefix; an external agent by its own key.
        let prefix = match Caller::of(cx) {
            Caller::Pat => actor.clone(),
            _ => format!("{}:", Caller::source(cx).unwrap_or_default()),
        };
        Ok(Self {
            actor,
            key: key.to_owned(),
            tool,
            json,
            prefix,
            confidence,
            reason,
            derived: String::new(),
        })
    }

    /// The C8 idempotency key of a proposal this request files.
    pub(crate) fn gate_key(&self) -> String {
        format!("campaigns:{}", self.derived)
    }

    /// The key of item `n` of a batch written through another module.
    pub(crate) fn item_key(&self, n: usize) -> String {
        format!("campaigns:{}:{n}", self.derived)
    }

    /// The request of the call running in this task, if it is a tool call.
    pub(crate) fn current() -> Option<Self> {
        CURRENT.try_with(Clone::clone).ok()
    }

    async fn seal(&mut self, conn: &mut PgConnection) -> Result<(), CampaignsError> {
        let hash: String = sqlx::query_scalar(
            "SELECT encode(sha256(convert_to($1 || chr(31) || $2 || chr(31) || $3, 'UTF8')), 'hex')",
        )
        .bind(&self.actor)
        .bind(&self.key)
        .bind(self.tool)
        .fetch_one(conn)
        .await
        .map_err(unavailable)?;
        self.derived = hash.chars().take(48).collect();
        Ok(())
    }

    /// The stored result, under a lock that makes two simultaneous first calls take turns.
    async fn replay(&self, conn: &mut PgConnection) -> Result<Option<Value>, CampaignsError> {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!("campaigns.request:{}:{}", self.actor, self.key))
            .execute(&mut *conn)
            .await
            .map_err(unavailable)?;
        let row: Option<(bool, Value)> = sqlx::query_as(
            "SELECT request_hash = encode(sha256(convert_to($3, 'UTF8')), 'hex'), result \
             FROM campaigns.agent_request WHERE actor_key = $1 AND idempotency_key = $2",
        )
        .bind(&self.actor)
        .bind(&self.key)
        .bind(&self.json)
        .fetch_optional(conn)
        .await
        .map_err(unavailable)?;
        match row {
            Some((true, result)) => Ok(Some(result)),
            Some((false, _)) => Err(CampaignsError::IdempotencyKeyReused),
            None => Ok(None),
        }
    }

    /// Takes the source's lock, then checks that one more write fits in the last minute.
    async fn admit(&self, conn: &mut PgConnection, now: Timestamp) -> Result<(), CampaignsError> {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!("campaigns.rate:{}", self.prefix))
            .execute(&mut *conn)
            .await
            .map_err(unavailable)?;
        let (count, oldest): (i64, Option<Timestamp>) = sqlx::query_as(
            "SELECT count(*), min(created_at) FROM campaigns.agent_request \
             WHERE starts_with(actor_key, $1) AND created_at > $2 - interval '1 minute'",
        )
        .bind(&self.prefix)
        .bind(now)
        .fetch_one(conn)
        .await
        .map_err(unavailable)?;
        if count < MAX_WRITES_PER_MINUTE {
            return Ok(());
        }
        let wait = oldest.map_or(60, |at| {
            let ends = at.as_jiff().as_second() + 60;
            u64::try_from((ends - now.as_jiff().as_second()).clamp(1, 60)).unwrap_or(60)
        });
        Err(CampaignsError::RateLimited {
            retry_after_secs: wait,
        })
    }

    async fn record(
        &self,
        conn: &mut PgConnection,
        at: Timestamp,
        result: &Value,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO campaigns.agent_request \
             (actor_key, idempotency_key, request_hash, result, created_at) \
             VALUES ($1, $2, encode(sha256(convert_to($3, 'UTF8')), 'hex'), $4, $5) \
             ON CONFLICT (actor_key, idempotency_key) DO NOTHING",
        )
        .bind(&self.actor)
        .bind(&self.key)
        .bind(&self.json)
        .bind(result)
        .bind(at)
        .execute(conn)
        .await?;
        Ok(())
    }
}

impl Service {
    /// Runs one agent write call exactly once per `(actor, key)` (see the module documentation).
    /// `work` answers the result that is stored and returned; its `campaign` member names the
    /// campaign the first write of an agent engages.
    pub(crate) async fn guarded<F, Fut, E>(
        &self,
        cx: &Ctx,
        mut request: Request,
        work: F,
    ) -> Result<Value, E>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<Value, E>>,
        E: From<CampaignsError>,
    {
        let fail = |e: Failure| E::from(CampaignsError::from(e));
        let mut lock = self.begin(cx).await.map_err(fail)?;
        request.seal(&mut lock).await?;
        if let Some(stored) = request.replay(&mut lock).await? {
            // A replay is a fresh read of what the first call made: it is answered only to a
            // caller who may still see (and, for an applied write, edit) that campaign.
            self.replayable(&mut lock, cx, &stored)
                .await
                .map_err(fail)?;
            lock.rollback().await.map_err(|e| fail(e.into()))?;
            return Ok(stored);
        }
        request.admit(&mut lock, cx.now()).await?;
        let result = CURRENT.scope(request.clone(), work()).await?;
        if let Some(campaign) = result["campaign"].as_str() {
            self.engage(&mut lock, cx, &request, campaign)
                .await
                .map_err(fail)?;
        }
        request
            .record(&mut lock, cx.now(), &result)
            .await
            .map_err(|e| E::from(unavailable(e)))?;
        lock.commit().await.map_err(|e| fail(e.into()))?;
        Ok(result)
    }

    /// Whether the caller may still be told the stored result of an earlier call: the module is
    /// writable for them, they can read the campaign it names (a campaign they lost access to is
    /// `NotFound`, as for any read), and an applied direct write still needs the edit role.
    async fn replayable(&self, tx: &mut Tx, cx: &Ctx, stored: &Value) -> Result<(), Failure> {
        self.module_access(cx, wrapt_authz::Action::Write)?;
        let campaign = stored["campaign"]
            .as_str()
            .or_else(|| stored["target"].as_str());
        let Some(which) = campaign.and_then(repo::parse_key) else {
            return Ok(());
        };
        let row = repo::read_campaign(tx, cx.principal(), which, false).await?;
        if matches!(stored["status"].as_str(), Some("proposed" | "recorded")) {
            return Ok(());
        }
        super::require_row(cx, wrapt_authz::Action::Write, &row.guard())?;
        let team = repo::team(tx, row.id).await?;
        if !super::role_of(cx, &row, &team).edits() {
            return Err(CampaignsError::Forbidden.into());
        }
        Ok(())
    }

    /// The first write of an agent to a campaign records one activity entry, once.
    async fn engage(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        request: &Request,
        campaign: &str,
    ) -> Result<(), Failure> {
        let Some(which) = repo::parse_key(campaign) else {
            return Ok(());
        };
        let row = match repo::read_campaign(tx, cx.principal(), which, false).await {
            Ok(row) => row,
            Err(Failure::Error(CampaignsError::NotFound)) => return Ok(()),
            Err(e) => return Err(e),
        };
        let source = Caller::source(cx).unwrap_or_default();
        let first = sqlx::query(
            "INSERT INTO campaigns.agent_first_write (campaign_id, source, created_at) \
             VALUES ($1, $2, $3) ON CONFLICT (campaign_id) DO NOTHING",
        )
        .bind(row.id)
        .bind(&source)
        .bind(cx.now())
        .execute(&mut **tx)
        .await?
        .rows_affected()
            == 1;
        if first {
            self.emit(
                tx,
                "campaigns.agent.engaged",
                &row,
                &AgentEngagedV1 {
                    source,
                    tool: request.tool.to_owned(),
                },
                facets(&row.status, &row.kind),
            )
            .await?;
        }
        Ok(())
    }

    /// Inside the transaction of a write's effect: records the call's result so that the effect
    /// and its replay row commit together. Does nothing outside a tool call.
    pub(crate) async fn record_effect(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        result: impl FnOnce() -> Value,
    ) -> Result<(), Failure> {
        if let Some(request) = Request::current() {
            request.record(tx, cx.now(), &result()).await?;
        }
        Ok(())
    }
}
