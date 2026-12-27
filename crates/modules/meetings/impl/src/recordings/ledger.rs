//! The ingest ledger (`meetings.recording_ingest`): every Files ingest a fetch
//! starts is written down with the owner and reference it used, so a file that no recording row
//! holds stays owed to cleanup until Files answers, whatever happened to the recording since
//! (a new generation, a skip, a merge).
//!
//! CC3 review M7 adds a second kind of entry, `package`: the HLS bundle of one generation. It
//! keeps the owner of the generation's raw entry, so a bundle published in Files and never
//! attached is found and purged under its original owner even after a merge.

use std::time::Duration;

use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_files_api::{FilesError, PurgeOutcome};

use crate::SCHEMA;
use crate::deps::MeetingsDeps;
use crate::failure::Failure;

/// The kind of a raw ingest entry.
pub(super) const RAW: &str = "raw";
/// The kind of a packaged bundle entry.
pub(super) const PACKAGE: &str = "package";

/// How long a held orphan waits for the next try.
pub(super) const HELD_RETRY: Duration = Duration::from_secs(24 * 60 * 60);

/// Files keeps a pending upload for 24 h and an open attempt for 6 h: a row older than this
/// with no file found has nothing left in Files.
pub(super) const UNRESOLVED_AFTER: Duration = Duration::from_secs(31 * 60 * 60);

/// How far a row that cannot be resolved yet is pushed ahead, so it never blocks a batch.
pub(super) const RECHECK: Duration = Duration::from_secs(30 * 60);

pub(super) fn after(now: Timestamp, by: Duration) -> Timestamp {
    Timestamp::from_jiff(now.as_jiff() + jiff::SignedDuration::try_from(by).unwrap_or_default())
}

pub(super) fn before(now: Timestamp, by: Duration) -> Timestamp {
    Timestamp::from_jiff(now.as_jiff() - jiff::SignedDuration::try_from(by).unwrap_or_default())
}

/// Writes the ingest down (once per generation) and returns the owner and reference to use:
/// the first ones, even when the recording has moved to another meeting since.
pub(super) async fn begin(
    tx: &mut Tx,
    recording: Uuid,
    generation: i64,
    meeting: Uuid,
    owner_ref: &str,
    ingest_ref: &str,
    now: Timestamp,
) -> Result<(String, String), Failure> {
    sqlx::query(
        "INSERT INTO meetings.recording_ingest (recording_id, generation, owner_meeting_id, \
           owner_ref, ingest_ref, state, next_check_at, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, $5, 'open', $6, $6, $6) \
         ON CONFLICT (recording_id, generation, kind) DO NOTHING",
    )
    .bind(recording)
    .bind(generation)
    .bind(meeting)
    .bind(owner_ref)
    .bind(ingest_ref)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(planned(tx, recording, generation)
        .await?
        .unwrap_or_else(|| (owner_ref.to_owned(), ingest_ref.to_owned())))
}

/// The owner and reference an earlier attempt of this generation used, if one started.
pub(super) async fn planned(
    tx: &mut Tx,
    recording: Uuid,
    generation: i64,
) -> Result<Option<(String, String)>, Failure> {
    Ok(sqlx::query_as(
        "SELECT owner_ref, ingest_ref FROM meetings.recording_ingest \
         WHERE recording_id = $1 AND generation = $2 AND kind = 'raw'",
    )
    .bind(recording)
    .bind(generation)
    .fetch_optional(&mut **tx)
    .await?)
}

/// A recording row holds the file now.
pub(super) async fn linked(
    tx: &mut Tx,
    recording: Uuid,
    generation: i64,
    file: Uuid,
    now: Timestamp,
) -> Result<(), Failure> {
    linked_kind(tx, RAW, recording, generation, file, now).await
}

/// As [`linked`], for an entry of `kind`.
pub(super) async fn linked_kind(
    tx: &mut Tx,
    kind: &str,
    recording: Uuid,
    generation: i64,
    file: Uuid,
    now: Timestamp,
) -> Result<(), Failure> {
    sqlx::query(
        "UPDATE meetings.recording_ingest SET state = 'linked', file_id = $3, updated_at = $4 \
         WHERE recording_id = $1 AND generation = $2 AND kind = $5",
    )
    .bind(recording)
    .bind(generation)
    .bind(file)
    .bind(now)
    .bind(kind)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// No recording row can hold the file: it is owed to cleanup, to be paid right after the commit.
pub(super) async fn orphaned(
    tx: &mut Tx,
    recording: Uuid,
    generation: i64,
    file: Uuid,
    now: Timestamp,
) -> Result<(), Failure> {
    orphaned_kind(tx, RAW, recording, generation, file, now).await
}

/// As [`orphaned`], for an entry of `kind`.
pub(super) async fn orphaned_kind(
    tx: &mut Tx,
    kind: &str,
    recording: Uuid,
    generation: i64,
    file: Uuid,
    now: Timestamp,
) -> Result<(), Failure> {
    sqlx::query(
        "UPDATE meetings.recording_ingest SET state = 'open', file_id = $3, next_check_at = $4, \
           updated_at = $4 WHERE recording_id = $1 AND generation = $2 AND kind = $5",
    )
    .bind(recording)
    .bind(generation)
    .bind(file)
    .bind(now)
    .bind(kind)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Purges an orphaned file and settles its row: cleaned when Files purged it, kept for a day
/// ahead when a legal hold keeps it, untouched (the sweep tries again) when Files is down.
/// Returns whether Files answered.
pub(super) async fn purge_orphan(
    deps: &MeetingsDeps,
    cx: &Ctx,
    recording: Uuid,
    generation: i64,
    file: Uuid,
) -> Result<bool, Failure> {
    purge_orphan_kind(deps, cx, RAW, recording, generation, file).await
}

/// As [`purge_orphan`], for an entry of `kind`. A meeting under a legal hold (C15)
/// keeps the obligation: the row is looked at again a day later.
pub(super) async fn purge_orphan_kind(
    deps: &MeetingsDeps,
    cx: &Ctx,
    kind: &str,
    recording: Uuid,
    generation: i64,
    file: Uuid,
) -> Result<bool, Failure> {
    if super::hold::recording_held(deps, cx, recording, generation, kind).await? {
        let now = cx.now();
        let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
        sqlx::query(
            "UPDATE meetings.recording_ingest SET state = 'open', file_id = $4, next_check_at = $5, \
               updated_at = $6 WHERE recording_id = $1 AND generation = $2 AND kind = $3",
        )
        .bind(recording)
        .bind(generation)
        .bind(kind)
        .bind(file)
        .bind(after(now, HELD_RETRY))
        .bind(now)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        return Ok(true);
    }
    let held = match deps.files.purge(cx, file).await {
        Ok(PurgeOutcome::Held) => true,
        Ok(PurgeOutcome::Purged) | Err(FilesError::NotFound) => false,
        Err(e) => {
            tracing::warn!(error = %e, "an unlinked recording file stays owed to the sweep");
            return Ok(false);
        }
    };
    let now = cx.now();
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    sqlx::query(
        "UPDATE meetings.recording_ingest SET \
           state = CASE WHEN $3 THEN 'open' ELSE 'cleaned' END, file_id = $4, legal_hold = $3, \
           next_check_at = CASE WHEN $3 THEN $5 ELSE next_check_at END, updated_at = $6 \
         WHERE recording_id = $1 AND generation = $2 AND kind = $7",
    )
    .bind(recording)
    .bind(generation)
    .bind(held)
    .bind(file)
    .bind(after(now, HELD_RETRY))
    .bind(now)
    .bind(kind)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// Writes the package down (once per generation) before Files is called, and returns the owner
/// and reference to use: the owner of this generation's raw entry (the first attempt's, whatever
/// merged since), else the meeting's own.
pub(super) async fn begin_package(
    tx: &mut Tx,
    recording: Uuid,
    generation: i64,
    meeting: Uuid,
    meeting_key: &str,
    package_ref: &str,
    now: Timestamp,
) -> Result<(String, String), Failure> {
    let raw: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT owner_meeting_id, owner_ref FROM meetings.recording_ingest \
         WHERE recording_id = $1 AND generation = $2 AND kind = 'raw'",
    )
    .bind(recording)
    .bind(generation)
    .fetch_optional(&mut **tx)
    .await?;
    let (owner_meeting, owner_ref) = raw.unwrap_or_else(|| (meeting, meeting_key.to_owned()));
    sqlx::query(
        "INSERT INTO meetings.recording_ingest (recording_id, generation, kind, owner_meeting_id, \
           owner_ref, ingest_ref, package_ref, state, next_check_at, created_at, updated_at) \
         VALUES ($1, $2, 'package', $3, $4, $5, $5, 'open', $6, $6, $6) \
         ON CONFLICT (recording_id, generation, kind) DO NOTHING",
    )
    .bind(recording)
    .bind(generation)
    .bind(owner_meeting)
    .bind(&owner_ref)
    .bind(package_ref)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(sqlx::query_as(
        "SELECT owner_ref, ingest_ref FROM meetings.recording_ingest \
         WHERE recording_id = $1 AND generation = $2 AND kind = 'package'",
    )
    .bind(recording)
    .bind(generation)
    .fetch_one(&mut **tx)
    .await?)
}
