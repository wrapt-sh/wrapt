//! The lifecycle sweeps (plan D11, THR-FR-101 to 104): idle suspend, the waiting-for-reply
//! notice, the 14-day TTL and the tiering of cold workspaces. Each sweep selects candidates in one
//! short transaction, then re-checks and acts on every thread in its own, so one failure never
//! blocks the rest, and each is idempotent (the jobs run again after a lost lease).

use jiff::SignedDuration;
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::{ProcessKind, RetryPolicy, begin_bounded, retry_tx};
use wrapt_threads_api::{
    SandboxDesiredState, ThreadFinishedV1, ThreadStatus, ThreadSuspendedV1, ThreadTtlWarningV1,
    ThreadWaitingForReplyV1, ThreadsError,
};

use crate::lifecycle::Input;
use crate::repo::{self, Which};
use crate::service::transition::Extra;
use crate::service::{Failure, Service};
use crate::{IDLE_SUSPEND_MINUTES, SCHEMA, ThreadsDeps};

const BATCH: i64 = 200;

/// A member is present only with input in the last ten minutes (THR-FR-101).
pub const PRESENCE_MINUTES: i64 = 10;
/// The shortest and longest idle limit the setting may hold; a stored value outside the range is
/// clamped, so a bad row can never suspend threads at once.
pub const IDLE_MINUTES_RANGE: (u32, u32) = (10, 240);

fn system(deps: &ThreadsDeps) -> Ctx {
    Ctx::system("threads.sweeps", deps.clock.clone())
}

pub(crate) fn minus_secs(ts: Timestamp, secs: i64) -> Timestamp {
    Timestamp::from_jiff(ts.as_jiff() - SignedDuration::from_secs(secs))
}

/// The idle limit in minutes, clamped to the setting's bounds.
fn idle_limit(deps: &ThreadsDeps) -> i64 {
    let (min, max) = IDLE_MINUTES_RANGE;
    i64::from(deps.settings.get(&IDLE_SUSPEND_MINUTES).clamp(min, max))
}

/// Suspends every `idle` thread that has had no activity for `threads.idle_suspend_minutes`, has
/// nobody present (no member with input in the last ten minutes) and is not kept awake. An open
/// tab sends no input, so it never keeps a thread awake. Returns how many it suspended.
///
/// # Errors
/// `Unavailable` when the candidates cannot be read.
pub async fn idle_suspend(deps: &ThreadsDeps) -> Result<usize, ThreadsError> {
    let cx = system(deps);
    let now = cx.now();
    let limit = idle_limit(deps);
    let ids: Vec<Uuid> = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        Box::pin(async move {
            Ok::<_, Failure>(
                sqlx::query_scalar(IDLE_CANDIDATES)
                    .bind(minus_secs(now, limit * 60))
                    .bind(now)
                    .bind(minus_secs(now, PRESENCE_MINUTES * 60))
                    .bind(None::<Uuid>)
                    .bind(BATCH)
                    .fetch_all(&mut **tx)
                    .await?,
            )
        })
    })
    .await
    .map_err(ThreadsError::from)?;
    let service = Service::new(deps.clone());
    let mut suspended = 0;
    for id in ids {
        let done = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
            let service = service.clone();
            let cx = cx.clone();
            Box::pin(async move {
                let mut row = repo::read_system(tx, Which::Id(id), true).await?;
                // The thread may have moved on since the scan: check again under the lock.
                let still: Option<Uuid> = sqlx::query_scalar(IDLE_CANDIDATES)
                    .bind(minus_secs(now, limit * 60))
                    .bind(now)
                    .bind(minus_secs(now, PRESENCE_MINUTES * 60))
                    .bind(Some(id))
                    .bind(1_i64)
                    .fetch_optional(&mut **tx)
                    .await?;
                if still.is_none() || row.status != ThreadStatus::Idle {
                    return Ok::<_, Failure>(None);
                }
                let extra = Extra {
                    reason: "idle",
                    messages_wake: true,
                    ..Extra::default()
                };
                let applied = service
                    .transition(tx, &cx, &mut row, Input::SuspendRequested, &extra)
                    .await?;
                if !applied.changed {
                    return Ok(None);
                }
                service
                    .emit(
                        tx,
                        &row,
                        "threads.thread.suspended",
                        &ThreadSuspendedV1 {
                            by: None,
                            reason: "idle".into(),
                            admins: Vec::new(),
                            title: None,
                        },
                    )
                    .await?;
                let note = service
                    .append_note(
                        tx,
                        &row,
                        cx.now(),
                        "idle.suspended",
                        &format!("Suspended after {limit} minutes without activity."),
                    )
                    .await?;
                Ok(Some(note))
            })
        })
        .await;
        match done {
            Ok(Some(note)) => {
                crate::chat::publish(deps, std::slice::from_ref(&note)).await;
                suspended += 1;
            }
            Ok(None) => {}
            Err(e) => {
                tracing::warn!(error = %ThreadsError::from(e), "idle-suspending one thread failed");
            }
        }
    }
    Ok(suspended)
}

/// Idle threads past the limit with nobody present; `$4` narrows to one thread, `$5` is the batch.
const IDLE_CANDIDATES: &str = "SELECT t.id FROM threads.thread t
    WHERE t.status = 'idle' AND t.deleted_at IS NULL AND t.kind <> 'loop_run'
      AND COALESCE(GREATEST(t.idle_since, t.last_activity_at), t.updated_at) <= $1
      AND (t.keep_awake_until IS NULL OR t.keep_awake_until <= $2)
      AND NOT EXISTS (SELECT 1 FROM threads.thread_member m
                      WHERE m.thread_id = t.id AND m.last_input_at > $3)
      AND ($4::uuid IS NULL OR t.id = $4)
    ORDER BY t.number LIMIT $5";

/// How long an idle thread awaits a reply before the owner is told (PRD-04 "Waiting").
pub const WAITING_MINUTES: i64 = 5;

/// The title a notice may carry: none for a thread that holds a restricted data class, so the
/// Inbox line is neutral (ADR-0019).
pub(crate) fn notice_title(row: &repo::ThreadRow) -> Option<String> {
    (row.data_class.is_none() && row.classes.is_empty()).then(|| row.title.clone())
}

/// Records that `key` was handled and returns whether this was the first time. Keys are
/// remembered in `threads.processed_event`, so a sweep that runs twice raises one notice.
async fn first_time(
    tx: &mut wrapt_db::Tx,
    consumer: &str,
    key: &str,
    now: Timestamp,
) -> Result<bool, Failure> {
    let inserted: Option<i32> = sqlx::query_scalar(
        "INSERT INTO threads.processed_event (consumer, event_id, processed_at)
         VALUES ($1, $2, $3) ON CONFLICT DO NOTHING RETURNING 1",
    )
    .bind(consumer)
    .bind(crate::sandbox::dedupe_id(key))
    .bind(now)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(inserted.is_some())
}

/// Threads that ended a turn and have waited for a reply for five minutes with nobody present;
/// `$2` narrows to one thread, `$3` is the batch.
const WAITING_CANDIDATES: &str = "SELECT t.id FROM threads.thread t
    WHERE t.status = 'idle' AND t.waiting_reason = 'reply' AND t.deleted_at IS NULL
      AND t.kind <> 'loop_run'
      AND t.idle_since <= $1
      AND NOT EXISTS (SELECT 1 FROM threads.thread_member m
                      WHERE m.thread_id = t.id AND m.last_input_at > $4)
      AND ($2::uuid IS NULL OR t.id = $2)
    ORDER BY t.number LIMIT $3";

/// Tells the owner (the event `threads.thread.waiting_for_reply`, Inbox `threads.waiting_for_reply`)
/// once per wait about every idle thread that has awaited a reply for five minutes with nobody
/// present. Returns how many notices it raised.
///
/// # Errors
/// `Unavailable` when the candidates cannot be read.
pub async fn waiting(deps: &ThreadsDeps) -> Result<usize, ThreadsError> {
    let cx = system(deps);
    let now = cx.now();
    let since = minus_secs(now, WAITING_MINUTES * 60);
    let present = minus_secs(now, PRESENCE_MINUTES * 60);
    let ids: Vec<Uuid> = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        Box::pin(async move {
            Ok::<_, Failure>(
                sqlx::query_scalar(WAITING_CANDIDATES)
                    .bind(since)
                    .bind(None::<Uuid>)
                    .bind(BATCH)
                    .bind(present)
                    .fetch_all(&mut **tx)
                    .await?,
            )
        })
    })
    .await
    .map_err(ThreadsError::from)?;
    let service = Service::new(deps.clone());
    let mut raised = 0;
    for id in ids {
        let done = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
            let service = service.clone();
            Box::pin(async move {
                let row = repo::read_system(tx, Which::Id(id), true).await?;
                let still: Option<Uuid> = sqlx::query_scalar(WAITING_CANDIDATES)
                    .bind(since)
                    .bind(Some(id))
                    .bind(1_i64)
                    .bind(present)
                    .fetch_optional(&mut **tx)
                    .await?;
                let Some(idle_since) = row.idle_since.filter(|_| still.is_some()) else {
                    return Ok::<_, Failure>(false);
                };
                let key = format!("waiting:{}:{}", row.id, idle_since.as_microsecond());
                if !first_time(tx, "threads.waiting", &key, now).await? {
                    return Ok(false);
                }
                service
                    .emit(
                        tx,
                        &row,
                        "threads.thread.waiting_for_reply",
                        &ThreadWaitingForReplyV1 {
                            owner_id: row.owner_id,
                            title: notice_title(&row),
                            waiting_minutes: u32::try_from(WAITING_MINUTES).unwrap_or(5),
                        },
                    )
                    .await?;
                Ok(true)
            })
        })
        .await;
        match done {
            Ok(true) => raised += 1,
            Ok(false) => {}
            Err(e) => {
                tracing::warn!(error = %ThreadsError::from(e), "raising one waiting notice failed");
            }
        }
    }
    Ok(raised)
}

/// Sends every held first message that waited [`crate::service::first_input::HOLD_MINUTES`]
/// minutes for its files, without them, and notes it in the chat (threads-composer TC6). Once
/// per draft: the release clears it under the thread's lock. Returns how many it released.
///
/// # Errors
/// `Unavailable` when the candidates cannot be read.
pub async fn first_input_release(deps: &ThreadsDeps) -> Result<usize, ThreadsError> {
    crate::service::first_input::release_lapsed(deps).await
}

/// Days a suspended thread may sleep before the owner is warned (THR-FR-104: two days before).
pub const TTL_WARNING_DAYS: i64 = 12;
/// Days a thread may stay suspended before it is finished automatically.
pub const TTL_FINISH_DAYS: i64 = 14;
/// The result line of an automatic finish.
pub const TTL_RESULT: &str = "Finished automatically after 14 days suspended";
/// Days a suspended workspace stays on hot storage.
pub const HOT_DAYS: i64 = 3;
/// Days a finished thread's workspace is kept before it is purged (THR-FR-103).
pub const PURGE_DAYS: i64 = 30;
const DAY_SECS: i64 = 24 * 60 * 60;

/// Suspended threads past the warning age; `$2` narrows to one thread, `$3` is the batch.
const TTL_CANDIDATES: &str = "SELECT t.id FROM threads.thread t
    WHERE t.status = 'suspended' AND t.deleted_at IS NULL
      AND COALESCE(t.suspended_at, t.updated_at) <= $1
      AND ($2::uuid IS NULL OR t.id = $2)
    ORDER BY t.number LIMIT $3";

/// Warns the owner of threads suspended for 12 days (event `threads.thread.ttl_warning`, once)
/// and finishes the ones suspended for 14 with the result "Finished automatically after 14 days
/// suspended", through the normal finish path (seat released, grant revoked,
/// `threads.thread.finished`). A sweep that comes late finishes without a warning. Returns how
/// many threads it warned or finished.
///
/// # Errors
/// `Unavailable` when the candidates cannot be read.
pub async fn ttl(deps: &ThreadsDeps) -> Result<usize, ThreadsError> {
    let cx = system(deps);
    let now = cx.now();
    let warn_before = minus_secs(now, TTL_WARNING_DAYS * DAY_SECS);
    let ids: Vec<Uuid> = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        Box::pin(async move {
            Ok::<_, Failure>(
                sqlx::query_scalar(TTL_CANDIDATES)
                    .bind(warn_before)
                    .bind(None::<Uuid>)
                    .bind(BATCH)
                    .fetch_all(&mut **tx)
                    .await?,
            )
        })
    })
    .await
    .map_err(ThreadsError::from)?;
    let service = Service::new(deps.clone());
    let mut acted = 0;
    for id in ids {
        let done = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
            let service = service.clone();
            let cx = cx.clone();
            Box::pin(async move {
                let mut row = repo::read_system(tx, Which::Id(id), true).await?;
                let still: Option<Uuid> = sqlx::query_scalar(TTL_CANDIDATES)
                    .bind(warn_before)
                    .bind(Some(id))
                    .bind(1_i64)
                    .fetch_optional(&mut **tx)
                    .await?;
                if still.is_none() || row.status != ThreadStatus::Suspended {
                    return Ok::<_, Failure>(None);
                }
                let since: Timestamp = sqlx::query_scalar(
                    "SELECT COALESCE(suspended_at, updated_at) FROM threads.thread WHERE id = $1",
                )
                .bind(id)
                .fetch_one(&mut **tx)
                .await?;
                let age = (now.as_microsecond() - since.as_microsecond()) / 1_000_000;
                if age >= TTL_FINISH_DAYS * DAY_SECS {
                    let extra = Extra {
                        reason: "ttl",
                        result: Some(TTL_RESULT.to_owned()),
                        ..Extra::default()
                    };
                    let applied = service
                        .transition(tx, &cx, &mut row, Input::FinishRequested, &extra)
                        .await?;
                    if !applied.changed {
                        return Ok(None);
                    }
                    service
                        .emit(
                            tx,
                            &row,
                            "threads.thread.finished",
                            &ThreadFinishedV1 {
                                by: None,
                                has_result: true,
                                forced: false,
                            },
                        )
                        .await?;
                    let note = service
                        .append_note(tx, &row, now, "ttl.finished", &format!("{TTL_RESULT}."))
                        .await?;
                    return Ok(Some(Some(note)));
                }
                let key = format!("ttl:{}:{}", row.id, since.as_microsecond());
                if !first_time(tx, "threads.ttl", &key, now).await? {
                    return Ok(None);
                }
                service
                    .emit(
                        tx,
                        &row,
                        "threads.thread.ttl_warning",
                        &ThreadTtlWarningV1 {
                            owner_id: row.owner_id,
                            title: notice_title(&row),
                            suspended_days: u32::try_from(age / DAY_SECS).unwrap_or(0),
                            finishes_at: Timestamp::from_jiff(
                                since.as_jiff()
                                    + SignedDuration::from_secs(TTL_FINISH_DAYS * DAY_SECS),
                            ),
                        },
                    )
                    .await?;
                Ok(Some(None))
            })
        })
        .await;
        match done {
            Ok(Some(note)) => {
                if let Some(note) = note {
                    crate::chat::publish(deps, std::slice::from_ref(&note)).await;
                }
                acted += 1;
            }
            Ok(None) => {}
            Err(e) => {
                tracing::warn!(error = %ThreadsError::from(e), "the TTL sweep failed for one thread");
            }
        }
    }
    Ok(acted)
}

/// Suspended threads whose workspace has been on hot storage for `$1`'s age.
const COLD_CANDIDATES: &str = "SELECT t.id FROM threads.thread t
    JOIN threads.sandbox s ON s.thread_id = t.id
    WHERE t.status = 'suspended' AND t.deleted_at IS NULL
      AND s.state = 'suspended_hot' AND s.desired_state = 'suspended'
      AND NOT s.snapshots_unsupported
      AND COALESCE(t.suspended_at, t.updated_at) <= $1
      AND ($2::uuid IS NULL OR t.id = $2)
    ORDER BY t.number LIMIT $3";

/// Finished threads whose snapshot has been kept for 30 days.
const PURGE_CANDIDATES: &str = "SELECT t.id FROM threads.thread t
    JOIN threads.sandbox s ON s.thread_id = t.id
    WHERE t.status = 'done' AND t.deleted_at IS NULL
      AND s.desired_state = 'finished'
      AND t.finished_at <= $1
      AND ($2::uuid IS NULL OR t.id = $2)
    ORDER BY t.number LIMIT $3";

async fn retier(
    deps: &ThreadsDeps,
    candidates: &'static str,
    before: Timestamp,
    desired: SandboxDesiredState,
) -> Result<usize, ThreadsError> {
    let cx = system(deps);
    let ids: Vec<Uuid> = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        Box::pin(async move {
            Ok::<_, Failure>(
                sqlx::query_scalar(candidates)
                    .bind(before)
                    .bind(None::<Uuid>)
                    .bind(BATCH)
                    .fetch_all(&mut **tx)
                    .await?,
            )
        })
    })
    .await
    .map_err(ThreadsError::from)?;
    // Threads under legal hold are left as they are (ADR-0019, SV7 plan D6): the tiering deletes
    // snapshots, so it asks the privacy service, as the sweeper's handlers do through their
    // snapshot. If the service cannot answer, nothing is touched this time.
    let held = deps
        .privacy
        .held(&cx, &ids)
        .await
        .map_err(|_| ThreadsError::Unavailable)?;
    let ids: Vec<Uuid> = ids.into_iter().filter(|id| !held.contains(id)).collect();
    let service = Service::new(deps.clone());
    let mut moved = 0;
    for id in ids {
        let done = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
            let service = service.clone();
            let cx = cx.clone();
            Box::pin(async move {
                let row = repo::read_system(tx, Which::Id(id), true).await?;
                let still: Option<Uuid> = sqlx::query_scalar(candidates)
                    .bind(before)
                    .bind(Some(id))
                    .bind(1_i64)
                    .fetch_optional(&mut **tx)
                    .await?;
                if still.is_none() {
                    return Ok::<_, Failure>(false);
                }
                service
                    .set_desired(tx, &row, desired, cx.now(), false)
                    .await?;
                Ok(true)
            })
        })
        .await;
        match done {
            Ok(true) => moved += 1,
            Ok(false) => {}
            Err(e) => {
                tracing::warn!(error = %ThreadsError::from(e), "tiering one workspace failed");
            }
        }
    }
    Ok(moved)
}

/// Asks the control plane to move workspaces that have been suspended and hot for three days to
/// cold storage (desired `cold`), and to delete the snapshots of threads finished for 30 days
/// (desired `purged`). Returns how many workspaces it moved.
///
/// # Errors
/// `Unavailable` when the candidates cannot be read.
pub async fn tiering(deps: &ThreadsDeps) -> Result<usize, ThreadsError> {
    let now = system(deps).now();
    let cold = retier(
        deps,
        COLD_CANDIDATES,
        minus_secs(now, HOT_DAYS * DAY_SECS),
        SandboxDesiredState::Cold,
    )
    .await?;
    let purged = retier(
        deps,
        PURGE_CANDIDATES,
        minus_secs(now, PURGE_DAYS * DAY_SECS),
        SandboxDesiredState::Purged,
    )
    .await?;
    Ok(cold + purged)
}

/// How many months ahead of the current one `threads.event` gets partitions.
pub const PARTITION_MONTHS_AHEAD: i32 = 2;

/// Months after which an empty monthly partition of `threads.event` is dropped: the default of
/// the `threads.transcripts` rule (the partitions only hold what that rule keeps).
pub const PARTITION_RETENTION_MONTHS: u32 = 12;

/// The first day (UTC) of the month `offset` months after the one `now` falls in.
fn month_start(now: Timestamp, offset: i32) -> Result<jiff::civil::Date, ThreadsError> {
    let date = now.as_jiff().to_zoned(jiff::tz::TimeZone::UTC).date();
    date.first_of_month()
        .checked_add(jiff::Span::new().months(offset))
        .map_err(|_| ThreadsError::Unavailable)
}

/// Creates the monthly range partitions of `threads.event` (`threads.event_pYYYYMM`) for the
/// month `now` falls in and the next two, so a write never has to wait for the job (the default
/// partition catches whatever comes first). PostgreSQL refuses a partition whose range already
/// has rows in the default partition, so for each new month the rows of its range are moved in
/// the same transaction: the table is built standalone, filled from the default partition and
/// attached. Idempotent: a month whose partition exists is left alone. Returns how many
/// partitions it created.
///
/// `ddl` is the composition root's migrator pool (`Platform.ddl`, as `events.partitions` uses
/// it), whose login role can `SET ROLE harness_migrator`. Only the owner of `threads.event` may
/// add partitions, so every transaction runs as `harness_migrator` (`SET LOCAL ROLE`), exactly
/// like `events.partitions`: the new partition belongs to `harness_migrator` and gets the threads
/// schema's default privileges (`harness_threads`: `SELECT, INSERT, UPDATE, DELETE`), whatever
/// the login role (ADR-0003). The module's own role cannot create partitions and is not given
/// the right to.
///
/// # Errors
/// `Unavailable` when the DDL pool cannot be reached, its login role cannot become
/// `harness_migrator`, or a statement fails (the job retries).
pub async fn event_partitions(ddl: &sqlx::PgPool, now: Timestamp) -> Result<usize, ThreadsError> {
    let created = create_partitions(ddl, now).await?;
    tune_existing_partitions(ddl).await.map_err(|e| {
        tracing::error!(error = %e, "tuning the event partitions failed");
        ThreadsError::Unavailable
    })?;
    drop_expired_partitions(ddl, now).await?;
    Ok(created)
}

async fn create_partitions(ddl: &sqlx::PgPool, now: Timestamp) -> Result<usize, ThreadsError> {
    let mut created = 0;
    for offset in 0..=PARTITION_MONTHS_AHEAD {
        let from = month_start(now, offset)?;
        let to = month_start(now, offset + 1)?;
        let name = format!("threads.event_p{:04}{:02}", from.year(), from.month());
        if add_partition(ddl, &name, from, to).await.map_err(|e| {
            let sqlstate = e
                .as_database_error()
                .and_then(sqlx::error::DatabaseError::code)
                .map_or_else(|| "-".to_owned(), std::borrow::Cow::into_owned);
            // 42501 on the first statement: the login role cannot SET ROLE harness_migrator.
            tracing::error!(partition = %name, sqlstate, "creating an event partition failed");
            ThreadsError::Unavailable
        })? {
            created += 1;
        }
    }
    Ok(created)
}

/// The year and month a partition named `event_pYYYYMM` holds.
fn partition_month(name: &str) -> Option<(i16, i8)> {
    let digits = name.strip_prefix("event_p")?;
    if digits.len() != 6 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (year, month) = (digits[..4].parse().ok()?, digits[4..].parse().ok()?);
    (1..=12).contains(&month).then_some((year, month))
}

/// Drops the monthly partitions of `threads.event` that are **empty** and lie wholly before the
/// `threads.transcripts` cutoff (twelve months back, [`PARTITION_RETENTION_MONTHS`]): the
/// retention sweeper deletes the old rows, this reclaims what is left. A partition that still
/// holds a row (a held thread's, for instance) is never dropped. Emptiness is checked under an
/// `ACCESS EXCLUSIVE` lock on the partition, so a concurrent insert cannot be lost. Runs as
/// `harness_migrator` on `ddl`, like [`event_partitions`]. Returns how many it dropped.
///
/// # Errors
/// `Unavailable` when the DDL pool cannot be reached or a statement fails (the job retries).
pub async fn drop_expired_partitions(
    ddl: &sqlx::PgPool,
    now: Timestamp,
) -> Result<usize, ThreadsError> {
    let cutoff = month_start(
        now,
        -i32::try_from(PARTITION_RETENTION_MONTHS).unwrap_or(12),
    )?;
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT c.relname FROM pg_inherits i JOIN pg_class c ON c.oid = i.inhrelid \
         WHERE i.inhparent = 'threads.event'::regclass ORDER BY c.relname",
    )
    .fetch_all(ddl)
    .await
    .map_err(|_| ThreadsError::Unavailable)?;
    let mut dropped = 0;
    for name in names {
        let Some((year, month)) = partition_month(&name) else {
            continue;
        };
        let Ok(from) = jiff::civil::Date::new(year, month, 1) else {
            continue;
        };
        let Ok(to) = from.checked_add(jiff::Span::new().months(1)) else {
            continue;
        };
        // Wholly before the cutoff month: its last day is earlier than the cutoff's first day.
        if to > cutoff {
            continue;
        }
        let table = format!("threads.{name}");
        if drop_if_empty(ddl, &table).await.map_err(|e| {
            tracing::error!(partition = %table, error = %e, "dropping an event partition failed");
            ThreadsError::Unavailable
        })? {
            dropped += 1;
        }
    }
    Ok(dropped)
}

/// A DDL transaction as `harness_migrator`. Sweeps run in a job, so it carries the worker's
/// statement timeout (60 s, ADR-0003): it bounds the `ACCESS EXCLUSIVE` section that the 5 s
/// `lock_timeout` does not.
async fn begin_migrator(
    ddl: &sqlx::PgPool,
) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, sqlx::Error> {
    let mut tx = begin_bounded(ddl, ProcessKind::Worker.default_statement_timeout()).await?;
    // First, so a pool that cannot become the owner fails before anything else.
    sqlx::query("SET LOCAL ROLE harness_migrator")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

async fn drop_if_empty(ddl: &sqlx::PgPool, table: &str) -> Result<bool, sqlx::Error> {
    let mut tx = begin_migrator(ddl).await?;
    sqlx::query("SET LOCAL lock_timeout = '5s'")
        .execute(&mut *tx)
        .await?;
    // `table` is `threads.event_pYYYYMM` built from digits that `partition_month` checked.
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "LOCK TABLE {table} IN ACCESS EXCLUSIVE MODE"
    )))
    .execute(&mut *tx)
    .await?;
    let used: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT EXISTS (SELECT 1 FROM {table})"
    )))
    .fetch_one(&mut *tx)
    .await?;
    if used {
        tx.rollback().await?;
        return Ok(false);
    }
    sqlx::query(sqlx::AssertSqlSafe(format!("DROP TABLE {table}")))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(true)
}

/// The storage options of a monthly `threads.event` partition (retention plan D7, profile P4: the
/// events are inserted once and removed by the retention sweeper or a partition drop). A
/// partitioned parent cannot carry them, so every partition is created with them.
const EVENT_PARTITION_OPTIONS: &str = "autovacuum_vacuum_scale_factor = 0.02, \
     autovacuum_vacuum_insert_scale_factor = 0.05, autovacuum_analyze_scale_factor = 0.05";

/// Sets [`EVENT_PARTITION_OPTIONS`] on the monthly partitions that have no storage options at all:
/// the ones an older version of the job created bare (a migration cannot loop over partitions). A
/// partition that already has options, perhaps set by hand, is left alone. Metadata only: a brief
/// `SHARE UPDATE EXCLUSIVE` lock per partition.
async fn tune_existing_partitions(ddl: &sqlx::PgPool) -> Result<(), sqlx::Error> {
    let bare: Vec<String> = sqlx::query_scalar(
        "SELECT quote_ident(n.nspname) || '.' || quote_ident(c.relname) \
         FROM pg_inherits i \
         JOIN pg_class c ON c.oid = i.inhrelid \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE i.inhparent = 'threads.event'::regclass \
           AND c.relname ~ '^event_p[0-9]{6}$' AND c.reloptions IS NULL \
         ORDER BY 1",
    )
    .fetch_all(ddl)
    .await?;
    for table in bare {
        let mut tx = begin_migrator(ddl).await?;
        sqlx::query("SET LOCAL lock_timeout = '5s'")
            .execute(&mut *tx)
            .await?;
        // `table` comes from the catalogue, quoted by `quote_ident`.
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "ALTER TABLE {table} SET ({EVENT_PARTITION_OPTIONS})"
        )))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
    }
    Ok(())
}

async fn add_partition(
    ddl: &sqlx::PgPool,
    name: &str,
    from: jiff::civil::Date,
    to: jiff::civil::Date,
) -> Result<bool, sqlx::Error> {
    let mut tx = begin_migrator(ddl).await?;
    let exists: Option<String> = sqlx::query_scalar("SELECT to_regclass($1)::text")
        .bind(name)
        .fetch_one(&mut *tx)
        .await?;
    if exists.is_some() {
        tx.rollback().await?;
        return Ok(false);
    }
    let bounds = format!("'{from} 00:00:00+00') TO ('{to} 00:00:00+00'");
    for sql in [
        "SET LOCAL lock_timeout = '5s'".to_owned(),
        // Writers to the default partition wait until the rows are moved.
        "LOCK TABLE threads.event_default IN ACCESS EXCLUSIVE MODE".to_owned(),
        format!(
            "CREATE TABLE {name} (LIKE threads.event INCLUDING DEFAULTS INCLUDING CONSTRAINTS INCLUDING INDEXES) \
             WITH ({EVENT_PARTITION_OPTIONS})"
        ),
        format!(
            "WITH moved AS (DELETE FROM threads.event_default
                            WHERE at >= '{from} 00:00:00+00' AND at < '{to} 00:00:00+00' RETURNING *)
             INSERT INTO {name} SELECT * FROM moved"
        ),
        format!("ALTER TABLE threads.event ATTACH PARTITION {name} FOR VALUES FROM ({bounds})"),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(sql)).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(true)
}

/// The active administrators, whom the Inbox items for pool and containment alerts name (a
/// describer is pure and the event view carries no role lookup).
///
/// # Errors
/// `Unavailable` when identity cannot be read.
pub(crate) async fn admin_ids(deps: &ThreadsDeps) -> Result<Vec<Uuid>, ThreadsError> {
    use wrapt_core::principal::Role;
    let cx = system(deps);
    let mut admins = Vec::new();
    let mut after = None;
    loop {
        let page = deps
            .identity
            .list_users(&cx, after, wrapt_identity::USER_PAGE_MAX)
            .await
            .map_err(|_| ThreadsError::Unavailable)?;
        admins.extend(
            page.users
                .iter()
                .filter(|u| u.role == Role::Admin && u.status == wrapt_identity::UserStatus::Active)
                .map(|u| u.id.as_uuid()),
        );
        match page.next {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    Ok(admins)
}

#[cfg(test)]
mod bounded_tests {
    use super::*;

    #[tokio::test]
    async fn a_sweep_ddl_transaction_carries_the_job_statement_timeout() {
        let test = wrapt_testkit::TestDb::new().await.unwrap();
        let mut tx = begin_migrator(test.admin()).await.unwrap();
        let seen: String = sqlx::query_scalar("SHOW statement_timeout")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        assert_eq!(seen, "1min");
    }
}
