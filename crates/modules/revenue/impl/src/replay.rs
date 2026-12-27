//! Replay from the archive (plan DT7c D8, ADR-0074 section 7): `revenue.replay` rebuilds the raw
//! rows of a time window from the archive objects.
//!
//! A line's personal fields come back where the customer's data key still exists and the customer
//! has no tombstone; everywhere else the fields hold pseudonyms, so neither path resurrects erased
//! data and the archive never needs rewriting. Rows are inserted with `_fetch_reason = replay`.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::{Ctx, FieldError, Timestamp};
use wrapt_jobs::{JobCtx, JobDraft, JobError, JobHandler, JobSpec};
use wrapt_revenue_api::{ReplaySource, RevenueError, SourceSummary};

use crate::RevenueDeps;
use crate::access::Need;
use crate::archive::{
    Access, ArchiveLine, EVENT_KIND, line_aad, open_fields, parse_object_key, read_object,
    row_of_line, source_prefix,
};
use crate::pii;
use crate::raw::{RawRow, SourceRef};
use crate::service::{Service, unavailable};

/// The job kind.
pub const REPLAY: &str = "revenue.replay";
/// Rows per insert.
const BATCH: usize = 500;
const HOUR_MS: i64 = 3_600_000;

/// The arguments of `revenue.replay`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplayArgs {
    /// The source.
    pub source_id: Uuid,
    /// Replay objects fetched at or after this time.
    pub from: Timestamp,
    /// Replay objects fetched before this time.
    pub to: Timestamp,
}

/// The job spec and handler of `revenue.replay`.
#[must_use]
pub fn replay_job(deps: RevenueDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: REPLAY,
            queue: "sync",
            max_attempts: 3,
            timeout: Duration::from_secs(60 * 60),
            critical: false,
        },
        Arc::new(Replay {
            service: crate::service(deps),
        }),
    )
}

struct Replay {
    service: Service,
}

impl JobHandler for Replay {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: ReplayArgs = job.args()?;
            let cx = Ctx::system("revenue.replay", self.service.deps.clock.clone());
            if !self.service.enabled(&cx) {
                return Ok(());
            }
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = self.service.run_replay(&cx, &args) => result
                    .map(|_| ())
                    .map_err(|e| JobError::retryable(format!("the replay failed ({e})"))),
            }
        })
    }
}

impl Service {
    pub(crate) async fn request_replay(
        &self,
        cx: &Ctx,
        key: &str,
        project: Option<&str>,
        input: ReplaySource,
    ) -> Result<SourceSummary, RevenueError> {
        self.check(cx, Need::Admin)?;
        if input.from >= input.to {
            return Err(RevenueError::Invalid(vec![FieldError::new(
                "/to",
                "range_empty",
                "The window must end after it starts.",
            )]));
        }
        let scope = self.key_scope(cx, project).await?;
        let mut tx = self.begin_w(cx).await?;
        let source = Self::source_by_key(&mut tx, key, &scope).await?;
        self.authorize_in_project(cx, wrapt_authz::Action::Write, source.project_id)
            .await?;
        let jobs = self.deps.jobs.get().ok_or(RevenueError::Unavailable)?;
        jobs.enqueue(
            &mut tx,
            JobDraft::new(
                REPLAY,
                &ReplayArgs {
                    source_id: source.id,
                    from: input.from,
                    to: input.to,
                },
            ),
        )
        .await
        .map_err(unavailable)?;
        let summary = Self::summary(&mut tx, source.id).await?;
        tx.commit().await.map_err(unavailable)?;
        self.attach_one(cx, summary).await
    }

    pub(crate) async fn access(
        &self,
        cx: &Ctx,
        source: &SourceRef,
        customer: &str,
    ) -> Result<Access, String> {
        let mut tx = self.begin(cx).await.map_err(|e| e.reason().to_owned())?;
        let salt: Option<Vec<u8>> = sqlx::query_scalar(
            "SELECT salt FROM revenue.privacy_tombstone WHERE source_id = $1 AND stripe_customer_id = $2",
        )
        .bind(source.id)
        .bind(customer)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        if let Some(salt) = salt {
            tx.rollback().await.map_err(|e| e.to_string())?;
            return Ok(Access::Erased(salt));
        }
        let key: Option<(String, Vec<u8>)> = sqlx::query_as(
            "SELECT key_ref, wrapped_key FROM revenue.pii_key WHERE source_id = $1 AND stripe_customer_id = $2",
        )
        .bind(source.id)
        .bind(customer)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        tx.rollback().await.map_err(|e| e.to_string())?;
        let Some((key_ref, blob)) = key else {
            return Ok(Access::Gone);
        };
        let aad = format!("harness.revenue.pii_key|{}|{customer}", source.id).into_bytes();
        match self.deps.keys.unwrap(&key_ref, &blob, &aad).await {
            Ok(dek) => Ok(Access::Key(dek)),
            Err(crate::archive::KeyError::Unavailable(e)) => Err(e),
            // A key this wrapper cannot open is as good as gone.
            Err(_) => Ok(Access::Gone),
        }
    }

    /// The raw row a line stands for, with the personal fields back where the key allows.
    async fn replay_row(
        &self,
        cx: &Ctx,
        source: &SourceRef,
        access: &mut HashMap<String, Access>,
        mut line: ArchiveLine,
    ) -> Result<Option<RawRow>, String> {
        if let Some(sealed) = line.pii.clone() {
            if !access.contains_key(&line.customer_id) {
                let found = self.access(cx, source, &line.customer_id).await?;
                access.insert(line.customer_id.clone(), found);
            }
            let aad = line_aad(&source.key, &line);
            let opened = match &access[&line.customer_id] {
                Access::Key(dek) => open_fields(dek, &aad, &sealed).ok().map(Ok),
                Access::Erased(salt) => Some(Err(salt.clone())),
                Access::Gone => Some(Err(source.id.as_bytes().to_vec())),
            };
            match opened {
                Some(Ok(fields)) => pii::merge(&mut line.payload, fields),
                Some(Err(salt)) => pii::stand_in(&mut line.payload, &sealed.fields, &salt),
                None => pii::stand_in(&mut line.payload, &sealed.fields, source.id.as_bytes()),
            }
        }
        // The writer's hook pseudonymises the rows of a customer erased since, whatever the line says.
        Ok(row_of_line(&source.key, &line).ok())
    }

    /// Replays the archive window of one source. Returns the rows written.
    ///
    /// # Errors
    /// A message when the store or the archive fails; a repeat starts over (the rows are the same).
    pub async fn run_replay(&self, cx: &Ctx, args: &ReplayArgs) -> Result<usize, String> {
        // Lines still in the outbox are part of the archive.
        self.flush_archive(cx).await?;
        let mut tx = self.begin_w(cx).await.map_err(|e| e.reason().to_owned())?;
        let key: Option<String> =
            sqlx::query_scalar("SELECT warehouse_id FROM revenue.source WHERE id = $1")
                .bind(args.source_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(|e| e.to_string())?;
        tx.rollback().await.map_err(|e| e.to_string())?;
        let Some(key) = key else {
            return Ok(0);
        };
        let source = SourceRef {
            id: args.source_id,
            key,
        };
        let from = args.from.as_jiff().as_millisecond();
        let to = args.to.as_jiff().as_millisecond();
        let writer = self.deps.writer();
        let mut access = HashMap::new();
        let mut batch = Vec::new();
        let mut written = 0;
        for object in self
            .deps
            .archive
            .list(&source_prefix(&source.key))
            .await
            .map_err(|e| e.to_string())?
        {
            let Some((hour_start, kind)) = parse_object_key(&object) else {
                continue;
            };
            // The path has the hour the line was queued in, which is at or after its fetch time.
            if kind == EVENT_KIND || hour_start + 2 * HOUR_MS <= from || hour_start - HOUR_MS >= to
            {
                continue;
            }
            for line in read_object(self.deps.archive.as_ref(), &object)
                .await
                .map_err(|e| e.to_string())?
            {
                if line.fetched_at < from || line.fetched_at >= to {
                    continue;
                }
                if let Some(row) = self.replay_row(cx, &source, &mut access, line).await? {
                    batch.push(row);
                }
                if batch.len() >= BATCH {
                    written += write(&writer, cx, &source, std::mem::take(&mut batch)).await?;
                }
            }
        }
        written += write(&writer, cx, &source, batch).await?;
        Ok(written)
    }
}

async fn write(
    writer: &crate::raw::RawWriter,
    cx: &Ctx,
    source: &SourceRef,
    rows: Vec<RawRow>,
) -> Result<usize, String> {
    writer
        .write(cx, source, rows)
        .await
        .map_err(|e| e.to_string())
}
