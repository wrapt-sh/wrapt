//! Compaction (plan D7 "Compaction"): folds old update rows into the document's snapshot.
//!
//! Per document one transaction: the store's compaction lock ([`CollabStore::lock_compaction`];
//! overlapping compactors serialize), the snapshot row locked (an empty one is inserted first when
//! absent), the rows after the snapshot that are older than 60 s **and not newer than the
//! module's watermark** ([`CollabStore::compaction_watermark`]: Notes' projection `doc_seq`;
//! attribution reaches the projection first), applied to the snapshot state; the new state (zstd)
//! is written with the new `upto_seq` only when it is greater than the stored one, and exactly the
//! folded rows are deleted. Rows of one document are written only by the leader, one write in
//! flight, so seq order is commit order and nothing below the chosen bound can appear later.
//! Compaction needs no leader and runs in a worker.
//!
//! The job kind and the schedule name are `<schema>.compact` (derived from
//! [`CollabStore::schema`]).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures_core::future::BoxFuture;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::time::{Clock, Timestamp};
use wrapt_db::{Db, Tx, TxOptions};
use wrapt_doc_format::yjs;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};
use yrs::updates::encoder::Encode;
use yrs::{ReadTxn, Transact};

use crate::error::CollabError;
use crate::hooks::{CollabHooks, CommitFault, CommitSite};
use crate::loader::{apply_update, unzip};
use crate::store::{CandidateRule, CollabStore, FoldWindow, UpdateRow};

/// Rows younger than this are never folded (D7).
pub const MIN_ROW_AGE: Duration = Duration::from_secs(60);

/// A document with more rows than this is a candidate.
const CANDIDATE_ROWS: i64 = 200;
/// A document with more update bytes than this is a candidate.
const CANDIDATE_BYTES: i64 = 1024 * 1024;
/// A document whose newest row is older than this is a candidate.
const CANDIDATE_IDLE: Duration = Duration::from_secs(10 * 60);

/// What one compaction did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompactOutcome {
    /// Rows folded into the snapshot.
    pub folded: usize,
    /// The snapshot's `upto_seq` afterwards.
    pub upto_seq: i64,
}

/// The job kind of a module's compaction: `<schema>.compact`.
#[must_use]
pub fn compact_kind(store: &dyn CollabStore) -> &'static str {
    leak(format!("{}.compact", store.schema()))
}

/// Job specs hold `&'static str`; the few names a process derives are interned once.
fn leak(name: String) -> &'static str {
    static NAMES: Mutex<Option<HashMap<String, &'static str>>> = Mutex::new(None);
    let mut names = NAMES.lock().unwrap_or_else(PoisonError::into_inner);
    let names = names.get_or_insert_with(HashMap::new);
    if let Some(known) = names.get(&name) {
        return known;
    }
    let leaked: &'static str = Box::leak(name.clone().into_boxed_str());
    names.insert(name, leaked);
    leaked
}

fn cutoff(clock: &Arc<dyn Clock>, age: Duration) -> Timestamp {
    let now = clock.now();
    jiff::SignedDuration::try_from(age)
        .ok()
        .and_then(|age| now.as_jiff().checked_sub(age).ok())
        .map_or(now, Timestamp::from_jiff)
}

/// The snapshot state with `rows` applied, as zstd bytes and the encoded state vector.
pub(crate) struct Folded {
    pub(crate) state: Vec<u8>,
    pub(crate) state_vector: Vec<u8>,
}

/// Applies the rows to the stored (zstd) snapshot state.
pub(crate) fn fold(stored: &[u8], rows: &[UpdateRow]) -> Result<Folded, CollabError> {
    let doc = yjs::new_doc(None);
    if !stored.is_empty() {
        let state = unzip(stored)?;
        apply_update(&doc, &state).map_err(CollabError::Corrupt)?;
    }
    for row in rows {
        apply_update(&doc, &row.bytes).map_err(CollabError::Corrupt)?;
    }
    let state = zstd::bulk::compress(&yjs::encode_state(&doc), 3)
        .map_err(|e| CollabError::Db(e.to_string()))?;
    let state_vector = doc.transact().state_vector().encode_v1();
    Ok(Folded {
        state,
        state_vector,
    })
}

/// Compacts one document (see the module documentation). `min_age` is [`MIN_ROW_AGE`] in
/// production.
///
/// # Errors
/// [`CollabError::DocGone`] when the document does not exist, [`CollabError::Corrupt`] for stored
/// bytes that are not a document, [`CollabError::Db`] otherwise (also when a test refuses the
/// commit).
pub async fn compact_doc(
    db: &Db,
    store: &dyn CollabStore,
    clock: &Arc<dyn Clock>,
    hooks: Option<&Arc<dyn CollabHooks>>,
    doc: Uuid,
    min_age: Duration,
) -> Result<CompactOutcome, CollabError> {
    let cx = Ctx::system(format!("{}.compact", store.schema()), Arc::clone(clock));
    let mut tx = Tx::begin_with(
        db,
        store.schema(),
        &cx,
        TxOptions {
            statement_timeout: Some(Duration::from_secs(120)),
        },
    )
    .await?;
    match compact_in(&mut tx, store, clock, hooks, doc, min_age).await {
        Ok(outcome) => {
            tx.commit().await?;
            Ok(outcome)
        }
        // Nothing folded (or the snapshot is already further): nothing to commit.
        Err(Stop::Nothing(upto_seq)) => {
            tx.rollback().await?;
            Ok(CompactOutcome {
                folded: 0,
                upto_seq,
            })
        }
        Err(Stop::Failed(error)) => {
            let _ = tx.rollback().await;
            Err(error)
        }
    }
}

/// Why the transaction body ended before the commit.
enum Stop {
    /// Nothing to fold; the snapshot is at this `seq`.
    Nothing(i64),
    Failed(CollabError),
}

impl<E: Into<CollabError>> From<E> for Stop {
    fn from(error: E) -> Self {
        Self::Failed(error.into())
    }
}

async fn compact_in(
    tx: &mut Tx,
    store: &dyn CollabStore,
    clock: &Arc<dyn Clock>,
    hooks: Option<&Arc<dyn CollabHooks>>,
    doc: Uuid,
    min_age: Duration,
) -> Result<CompactOutcome, Stop> {
    store.lock_compaction(tx, doc).await?;
    if let Some(hooks) = hooks {
        hooks.after_compact_lock(doc).await;
    }
    store.ensure_snapshot(tx, doc, clock.now()).await?;
    let snapshot = store.snapshot_for_update(tx, doc).await?;
    let watermark = store.compaction_watermark(tx, doc).await?.unwrap_or(0);
    let rows = store
        .updates_to_fold(
            tx,
            doc,
            FoldWindow {
                after_seq: snapshot.upto_seq,
                watermark,
                older_than: cutoff(clock, min_age),
            },
        )
        .await?;
    let Some(last) = rows.last() else {
        return Err(Stop::Nothing(snapshot.upto_seq));
    };
    let new_upto = last.seq;
    let folded = fold(&snapshot.state, &rows)?;
    let written = store
        .write_snapshot(
            tx,
            doc,
            new_upto,
            &folded.state,
            &folded.state_vector,
            clock.now(),
        )
        .await?;
    if !written {
        // The snapshot is already further; never lower it.
        return Err(Stop::Nothing(snapshot.upto_seq));
    }
    let seqs: Vec<i64> = rows.iter().map(|row| row.seq).collect();
    store.delete_updates(tx, doc, &seqs).await?;
    let mut fault = CommitFault::None;
    if let Some(hooks) = hooks {
        hooks.before_commit(CommitSite::Compaction, doc).await;
        fault = hooks.commit_fault(CommitSite::Compaction, doc);
    }
    if fault == CommitFault::FailBeforeCommit {
        return Err(Stop::Failed(CollabError::Db(
            "commit refused by a test".to_owned(),
        )));
    }
    Ok(CompactOutcome {
        folded: seqs.len(),
        upto_seq: new_upto,
    })
}

/// Documents worth compacting: more than 200 rows after the snapshot, more than 1 MB of updates,
/// or a newest row older than 10 minutes.
///
/// # Errors
/// [`CollabError::Db`].
pub async fn candidates(
    db: &Db,
    store: &dyn CollabStore,
    clock: &Arc<dyn Clock>,
    limit: i64,
) -> Result<Vec<Uuid>, CollabError> {
    let cx = Ctx::system(format!("{}.compact", store.schema()), Arc::clone(clock));
    let mut tx = Tx::begin(db, store.schema(), &cx).await?;
    let ids = store
        .compaction_candidates(
            &mut tx,
            CandidateRule {
                rows: CANDIDATE_ROWS,
                bytes: CANDIDATE_BYTES,
                idle_before: cutoff(clock, CANDIDATE_IDLE),
                limit,
            },
        )
        .await;
    let _ = tx.rollback().await;
    ids
}

struct Compact {
    clock: Arc<dyn Clock>,
    store: Arc<dyn CollabStore>,
    kind: &'static str,
}

impl JobHandler for Compact {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let store = self.store.as_ref();
            let ids = candidates(cx.db(), store, &self.clock, 200)
                .await
                .map_err(|_| JobError::retryable("the compaction candidates cannot be read"))?;
            let (mut done, mut failed) = (0_usize, 0_usize);
            for id in &ids {
                match compact_doc(cx.db(), store, &self.clock, None, *id, MIN_ROW_AGE).await {
                    Ok(outcome) => done += outcome.folded,
                    Err(error) => {
                        failed += 1;
                        tracing::warn!(doc = %id, %error, "a document could not be compacted");
                    }
                }
            }
            tracing::info!(
                kind = self.kind,
                candidates = ids.len(),
                rows = done,
                failed,
                "compaction finished"
            );
            if failed > 0 && failed == ids.len() {
                return Err(JobError::retryable("no candidate could be compacted"));
            }
            Ok(())
        })
    }
}

/// The `<schema>.compact` kind and its handler (maintenance queue).
#[must_use]
pub fn compact_job(
    store: Arc<dyn CollabStore>,
    clock: Arc<dyn Clock>,
) -> (JobSpec, Arc<dyn JobHandler>) {
    let kind = compact_kind(store.as_ref());
    (
        JobSpec {
            kind,
            queue: "maintenance",
            max_attempts: 3,
            timeout: Duration::from_secs(10 * 60),
            critical: false,
        },
        Arc::new(Compact { clock, store, kind }),
    )
}

/// Every five minutes, never overlapping.
#[must_use]
pub fn compact_schedule(store: &dyn CollabStore) -> StaticSchedule {
    let kind = compact_kind(store);
    StaticSchedule {
        name: kind,
        cron: "*/5 * * * *",
        timezone: "UTC",
        kind,
        args: serde_json::json!({}),
        queue: None,
        misfire: Misfire::Skip,
        overlap: Overlap::Skip,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use yrs::{GetString, Text};

    use super::*;
    use crate::testing::{NullStore, null_deps};

    fn row(seq: i64, doc: &yrs::Doc, at: u32, text: &str) -> UpdateRow {
        let before = doc.transact().state_vector();
        let t = doc.get_or_insert_text("t");
        t.insert(&mut doc.transact_mut(), at, text);
        UpdateRow {
            seq,
            bytes: doc.transact().encode_diff_v1(&before),
        }
    }

    fn text_of(state_zstd: &[u8]) -> String {
        let doc = yjs::new_doc(None);
        apply_update(&doc, &unzip(state_zstd).unwrap()).unwrap();
        doc.get_or_insert_text("t").get_string(&doc.transact())
    }

    #[test]
    fn folding_applies_the_rows_to_the_stored_state() {
        let author = yjs::new_doc(Some(1));
        let first = row(1, &author, 0, "hello");
        let second = row(2, &author, 5, " world");
        // Start from a snapshot that holds the first row, fold the second.
        let snapshot = fold(&[], std::slice::from_ref(&first)).unwrap();
        assert_eq!(text_of(&snapshot.state), "hello");
        let folded = fold(&snapshot.state, std::slice::from_ref(&second)).unwrap();
        assert_eq!(text_of(&folded.state), "hello world");
        assert!(!folded.state_vector.is_empty());
        // Folding the same rows without the snapshot gives the same text.
        let direct = fold(&[], &[first, second]).unwrap();
        assert_eq!(text_of(&direct.state), "hello world");
    }

    #[test]
    fn corrupt_stored_bytes_are_reported_not_folded() {
        assert!(matches!(
            fold(b"not zstd", &[]),
            Err(CollabError::Corrupt(_))
        ));
        let bad = UpdateRow {
            seq: 1,
            bytes: vec![0xff, 0xff, 0xff],
        };
        assert!(matches!(fold(&[], &[bad]), Err(CollabError::Corrupt(_))));
    }

    #[tokio::test]
    async fn job_kind_and_schedule_names_come_from_the_schema() {
        let store = NullStore;
        assert_eq!(compact_kind(&store), "fake.compact");
        // Interned: the same name is the same string.
        assert!(std::ptr::eq(compact_kind(&store), compact_kind(&store)));
        let (spec, _) = compact_job(Arc::new(NullStore), null_deps().clock);
        assert_eq!(spec.kind, "fake.compact");
        assert_eq!(spec.queue, "maintenance");
        let schedule = compact_schedule(&store);
        assert_eq!(
            (schedule.name, schedule.kind),
            ("fake.compact", "fake.compact")
        );
        assert_eq!(schedule.cron, "*/5 * * * *");
    }

    #[tokio::test]
    async fn the_candidate_cutoff_is_in_the_past() {
        let clock = null_deps().clock;
        let now = clock.now();
        assert!(cutoff(&clock, Duration::from_secs(60)) < now);
    }

    #[tokio::test]
    async fn a_compaction_without_a_database_fails_with_a_database_error() {
        let deps = null_deps();
        let result = compact_doc(
            &deps.db,
            deps.store.as_ref(),
            &deps.clock,
            None,
            Uuid::now_v7(),
            MIN_ROW_AGE,
        )
        .await;
        assert!(matches!(result, Err(CollabError::Db(_))));
    }
}
