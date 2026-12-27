//! The hub's reads and writes of `threads.runner_pairing` (OV4c D6, D7). Plain runtime SQL in
//! the `threads` schema, each in its own short transaction.

use serde_json::Value;
use sqlx::Row as _;
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_db::{RetryPolicy, retry_tx};
use wrapt_events::{AclSnapshot, EventDraft, Subject};
use wrapt_threads_api::RunnerChangedV1;

use crate::runner::api::{subject_id, subject_ref};
use crate::sandbox::system;
use crate::service::{Failure, unavailable};
use crate::{SCHEMA, ThreadsDeps};

/// How long after it ended a pairing's machine is still looked for (D6).
pub(super) const TELL_WINDOW_MICROS: i64 = 30 * 24 * 3_600 * 1_000_000;

const COLUMNS: &str = "id, profile, state, link_direction, link_address, public_key, \
    fingerprint, account_id, ended_at, end_told_at, link_state, link_detail";

/// The part of a pairing the hub works with.
#[derive(Debug, Clone)]
pub(super) struct Row {
    pub(super) id: Uuid,
    pub(super) profile: String,
    pub(super) state: String,
    pub(super) direction: Option<String>,
    pub(super) address: Option<String>,
    pub(super) public_key: String,
    pub(super) fingerprint: String,
    pub(super) account_id: Uuid,
    pub(super) ended_at: Option<Timestamp>,
    pub(super) end_told_at: Option<Timestamp>,
    pub(super) link_state: Option<String>,
    pub(super) link_detail: Option<String>,
}

impl Row {
    fn from_row(r: &sqlx::postgres::PgRow) -> Result<Self, sqlx::Error> {
        Ok(Self {
            id: r.try_get("id")?,
            profile: r.try_get("profile")?,
            state: r.try_get("state")?,
            direction: r.try_get("link_direction")?,
            address: r.try_get("link_address")?,
            public_key: r.try_get("public_key")?,
            fingerprint: r.try_get("fingerprint")?,
            account_id: r.try_get("account_id")?,
            ended_at: r.try_get("ended_at")?,
            end_told_at: r.try_get("end_told_at")?,
            link_state: r.try_get("link_state")?,
            link_detail: r.try_get("link_detail")?,
        })
    }

    /// Pending or confirmed.
    pub(super) fn is_live(&self) -> bool {
        matches!(self.state.as_str(), "pending" | "confirmed")
    }

    /// Cancelled or replaced.
    pub(super) fn is_ended(&self) -> bool {
        matches!(self.state.as_str(), "cancelled" | "replaced")
    }
}

/// The oldest end the hub still tells a machine about.
fn cutoff(deps: &ThreadsDeps) -> Timestamp {
    let now = deps.clock.now().as_microsecond();
    Timestamp::from_microsecond(now.saturating_sub(TELL_WINDOW_MICROS))
        .unwrap_or_else(|_| deps.clock.now())
}

/// The pairing `id`, if there is one.
pub(super) async fn get(deps: &ThreadsDeps, id: Uuid) -> Result<Option<Row>, Failure> {
    let cx = system(deps);
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        Box::pin(async move {
            let q = format!("SELECT {COLUMNS} FROM threads.runner_pairing WHERE id = $1");
            let row = sqlx::query(sqlx::AssertSqlSafe(q))
                .bind(id)
                .fetch_optional(&mut **tx)
                .await?;
            Ok::<_, Failure>(row.as_ref().map(Row::from_row).transpose()?)
        })
    })
    .await
}

/// Whether any `runner_dials` pairing, in any state, records the machine key `line`.
pub(super) async fn any_runner_dials(deps: &ThreadsDeps, line: &str) -> Result<bool, Failure> {
    let cx = system(deps);
    let line = line.to_owned();
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let line = line.clone();
        Box::pin(async move {
            let found: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM threads.runner_pairing
                 WHERE link_direction = 'runner_dials' AND public_key = $1)",
            )
            .bind(line)
            .fetch_one(&mut **tx)
            .await?;
            Ok::<_, Failure>(found)
        })
    })
    .await
}

/// The `wrapt_dials` pairings the dialer works on: pending, confirmed, or ended within the
/// window and not yet told.
pub(super) async fn dial_rows(deps: &ThreadsDeps) -> Result<Vec<Row>, Failure> {
    let cx = system(deps);
    let cutoff = cutoff(deps);
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        Box::pin(async move {
            let q = format!(
                "SELECT {COLUMNS} FROM threads.runner_pairing
                 WHERE link_direction = 'wrapt_dials' AND link_address IS NOT NULL
                   AND (state IN ('pending', 'confirmed')
                        OR (state IN ('cancelled', 'replaced') AND end_told_at IS NULL
                            AND ended_at >= $1))
                 ORDER BY created_at"
            );
            let rows = sqlx::query(sqlx::AssertSqlSafe(q))
                .bind(cutoff)
                .fetch_all(&mut **tx)
                .await?;
            rows.iter()
                .map(Row::from_row)
                .collect::<Result<Vec<_>, _>>()
                .map_err(Failure::from)
        })
    })
    .await
}

/// Whether `row` ended recently enough and has not been told.
pub(super) fn tellable(deps: &ThreadsDeps, row: &Row) -> bool {
    row.is_ended() && row.end_told_at.is_none() && row.ended_at.is_some_and(|t| t >= cutoff(deps))
}

/// The states of the pairings `ids`.
pub(super) async fn states(
    deps: &ThreadsDeps,
    ids: &[Uuid],
) -> Result<Vec<(Uuid, String)>, Failure> {
    let cx = system(deps);
    let ids = ids.to_vec();
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let ids = ids.clone();
        Box::pin(async move {
            let rows: Vec<(Uuid, String)> =
                sqlx::query_as("SELECT id, state FROM threads.runner_pairing WHERE id = ANY($1)")
                    .bind(ids)
                    .fetch_all(&mut **tx)
                    .await?;
            Ok::<_, Failure>(rows)
        })
    })
    .await
}

/// Marks the ended pairings `ids` as told.
pub(super) async fn mark_told(deps: &ThreadsDeps, ids: &[Uuid]) -> Result<(), Failure> {
    if ids.is_empty() {
        return Ok(());
    }
    let cx = system(deps);
    let (ids, now) = (ids.to_vec(), deps.clock.now());
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let ids = ids.clone();
        Box::pin(async move {
            sqlx::query(
                "UPDATE threads.runner_pairing SET end_told_at = $2
                 WHERE id = ANY($1) AND end_told_at IS NULL AND state IN ('cancelled', 'replaced')",
            )
            .bind(ids)
            .bind(now)
            .execute(&mut **tx)
            .await?;
            Ok::<_, Failure>(())
        })
    })
    .await
}

/// Writes the link state of a pairing and announces it. Returns the profile when the row
/// changed, `None` when it already held this state or is gone.
pub(super) async fn write_state(
    deps: &ThreadsDeps,
    id: Uuid,
    state: &str,
    detail: Option<&str>,
) -> Result<Option<String>, Failure> {
    let cx = system(deps);
    let (state, detail, now) = (
        state.to_owned(),
        detail.map(str::to_owned),
        deps.clock.now(),
    );
    let by = cx.principal().user_id.as_uuid();
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let (state, detail) = (state.clone(), detail.clone());
        let events = deps.events.clone();
        Box::pin(async move {
            let profile: Option<String> = sqlx::query_scalar(
                "UPDATE threads.runner_pairing
                    SET link_state = $2, link_changed_at = $3, link_detail = $4
                  WHERE id = $1
                    AND (link_state IS DISTINCT FROM $2 OR link_detail IS DISTINCT FROM $4)
              RETURNING profile",
            )
            .bind(id)
            .bind(&state)
            .bind(now)
            .bind(&detail)
            .fetch_optional(&mut **tx)
            .await?;
            let Some(profile) = profile else {
                return Ok::<_, Failure>(None);
            };
            let payload = RunnerChangedV1 {
                action: "link_changed".to_owned(),
                name: Some(profile.clone()),
                scope: None,
                version: None,
                by,
            };
            let draft = EventDraft::new(
                "threads.runner.changed",
                Subject {
                    reference: subject_ref(&profile)?,
                    id: subject_id(&profile),
                    version: None,
                },
                &payload,
                AclSnapshot::org(),
            )
            .map_err(unavailable)?;
            events.emit(tx, draft).await.map_err(unavailable)?;
            Ok(Some(profile))
        })
    })
    .await
}

/// Audit details of a refused link; never a secret.
pub(super) fn refusal_details(
    row: &Row,
    state: &str,
    wrapt_fingerprint: &str,
    offered: Option<&[u16]>,
    supported: &[u16],
    update: Option<&str>,
) -> Value {
    serde_json::json!({
        "pairing": row.id.to_string(),
        "runner": row.profile,
        "state": state,
        "machine_fingerprint": row.fingerprint,
        "wrapt_fingerprint": wrapt_fingerprint,
        "peer_versions": offered,
        "wrapt_versions": supported,
        "update": update,
    })
}
