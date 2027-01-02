//! The contract suite of the collaboration runtime (ADR-0101 section 3, feature `contract`).
//!
//! Notes' collaboration tests, lifted and made generic: each scenario is an `async fn` over a
//! [`Wrapt`], the module's side of the test (a fresh database with its tables, a store, an
//! authority and a way to create and trash a document). A module runs the suite against its own
//! store and authority with [`contract_tests!`](crate::contract_tests) (one `#[tokio::test]` per
//! scenario) or [`run_all`] (all scenarios in one test, one fresh wrapt each).
//!
//! The scenarios read and write the canonical tables directly (`doc_update`, `doc_snapshot`,
//! `doc_client`, `doc_request` with the generic `doc_id` column, [`ddl`](crate::ddl)), so a store
//! over other tables does not run them as they are.

use std::future::Future;
use std::sync::Arc;

use async_trait::async_trait;
use sqlx::PgPool;
use wrapt_core::time::Clock;
use wrapt_db::Db;

use crate::authority::{CollabAuthority, DocId};
use crate::caller::Caller;
use crate::deps::CollabDeps;
use crate::store::CollabStore;

pub mod actor;
pub mod compaction;
pub mod election;
pub mod hooks;
pub mod ops;
pub mod recovery;
pub mod shutdown;
pub mod socket;
pub mod support;

/// What a [`Caller`] of the wrapt may do to a document made by [`Wrapt::create_doc`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rights {
    /// May read and write.
    Writer,
    /// May read, not write.
    Reader,
    /// Cannot see the document at all.
    Stranger,
}

/// The module's side of the contract tests. One wrapt is one fresh database.
#[async_trait]
pub trait Wrapt: Send + Sync {
    /// The application pool (roles as in production).
    fn db(&self) -> &Db;
    /// A pool that connects as the superuser, for setting up and inspecting rows.
    fn admin(&self) -> &PgPool;
    /// The clock the runtime uses.
    fn clock(&self) -> Arc<dyn Clock>;
    /// The store under test.
    fn store(&self) -> Arc<dyn CollabStore>;
    /// The authority under test.
    fn authority(&self) -> Arc<dyn CollabAuthority>;
    /// The qualified name of the module's document table (`id uuid` primary key), which the
    /// canonical tables reference.
    fn doc_table(&self) -> &str;
    /// Creates a live document.
    async fn create_doc(&self) -> DocId;
    /// Trashes a document: it is no longer live.
    async fn trash_doc(&self, doc: DocId);
    /// A caller with `rights` on every document the wrapt created.
    fn caller(&self, rights: Rights) -> Caller;
    /// Whether the module's compaction watermark follows a projection ([`project`](Self::project)).
    fn has_projection(&self) -> bool {
        false
    }
    /// Moves the module's projection of `doc` to `seq`, for a module whose
    /// [`compaction_watermark`](CollabStore::compaction_watermark) follows one. Returns `false`
    /// when the module has none (the watermark is the latest `seq`).
    async fn project(&self, doc: DocId, seq: i64) -> bool {
        let _ = (doc, seq);
        false
    }

    /// The dependencies of a runtime over this wrapt.
    fn deps(&self) -> CollabDeps {
        CollabDeps {
            db: self.db().clone(),
            clock: self.clock(),
            store: self.store(),
            authority: self.authority(),
        }
    }
}

/// The type of one scenario.
pub type Scenario =
    for<'a> fn(&'a dyn Wrapt) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send + 'a>>;

/// Calls `$callback!` with the path of every scenario, as `module::name` pairs.
#[macro_export]
#[doc(hidden)]
macro_rules! contract_scenarios {
    ($callback:path, $($arg:tt)*) => {
        $callback! {
            ($($arg)*) ;
            actor::a_document_loads_from_its_snapshot_and_the_updates_after_it
            actor::loading_a_missing_or_trashed_document_is_not_found
            actor::a_standby_cannot_open_documents
            actor::an_update_is_flushed_within_the_interval_and_then_acknowledged
            actor::one_write_is_in_flight_and_commits_keep_the_buffer_order
            actor::a_delete_only_update_is_acknowledged_after_its_flush_commits
            actor::frames_that_change_nothing_during_a_flush_are_acknowledged_when_it_commits
            actor::a_deletion_lost_in_a_crash_is_resent_by_the_resyncing_client_and_acknowledged
            actor::acknowledgements_of_an_earlier_flush_come_first_and_never_exceed_the_committed_frames
            actor::a_no_op_frame_behind_another_sessions_buffered_identical_update_waits_for_that_flush
            actor::two_large_updates_become_two_rows_in_one_transaction_acknowledged_together
            actor::a_5_mb_first_sync_step2_is_accepted_but_a_second_one_and_a_3_mb_update_end_the_session
            actor::a_flush_failing_before_commit_keeps_the_updates_and_retries
            actor::failures_for_longer_than_the_bound_close_the_sockets_with_1013
            actor::an_uncertain_commit_retires_the_actor_and_the_next_join_sees_the_committed_state
            actor::a_load_waits_for_an_open_write_transaction_and_sees_its_commit
            actor::a_load_waiting_for_a_transaction_that_rolls_back_does_not_see_its_rows
            actor::a_load_waiting_longer_than_the_bound_fails
            actor::an_idle_document_unloads_and_loads_again_on_demand
            actor::an_unflushed_actor_does_not_unload
            actor::over_the_hard_limit_the_document_is_read_only
            actor::a_viewer_receives_updates_but_its_frames_are_dropped
            actor::a_graceful_shutdown_flushes_every_actor_and_closes_sockets_with_1012
            actor::a_new_leader_loads_what_the_old_one_saved
            actor::the_memory_budget_refuses_new_documents_until_idle_ones_unload
            actor::a_deleted_document_ends_the_flush_with_doc_gone
            election::exactly_one_of_two_runtimes_leads_with_epoch_one
            election::terminating_the_leaders_lock_backend_makes_the_other_lead_with_a_higher_epoch
            election::the_old_leaders_next_fenced_write_aborts_and_it_steps_down
            election::a_standby_has_no_fence
            election::graceful_cancellation_unlocks_and_the_standby_leads_at_once
            compaction::old_projected_rows_fold_into_a_snapshot_and_the_document_is_unchanged
            compaction::only_rows_older_than_60_seconds_and_not_newer_than_the_projection_fold
            compaction::a_repeated_compaction_never_lowers_the_snapshot
            compaction::two_compactions_started_together_serialize_and_end_with_the_newest_snapshot
            compaction::a_load_while_a_compaction_is_uncommitted_reads_the_same_document_before_and_after
            compaction::loads_racing_a_compaction_never_see_a_mix
            compaction::candidates_are_documents_with_many_rows_many_bytes_or_an_idle_tail
            compaction::compacting_a_missing_document_is_doc_gone
            compaction::the_job_and_its_schedule_are_declared
            recovery::a_leader_restart_reloads_every_saved_change
            recovery::a_crashed_leaders_unsaved_changes_are_resent_by_the_client_and_saved_by_the_next
            recovery::a_graceful_shutdown_flushes_every_document_before_it_closes
            shutdown::a_cancelled_runtime_leaves_no_backend_and_no_task_behind
            shutdown::a_stop_saves_every_document_even_at_the_second_attempt
            shutdown::a_stop_that_cannot_save_a_document_says_so
            shutdown::a_stop_tells_once_of_a_document_that_ended_badly_before
            shutdown::a_stop_tells_of_what_a_lost_leadership_left_unsaved
            shutdown::a_document_that_was_opened_again_is_saved_like_every_other
            shutdown::a_stop_waits_for_what_the_module_still_writes
            shutdown::a_stop_does_not_wait_for_what_people_still_send
            shutdown::a_document_that_is_being_opened_does_not_outlive_the_stop
            shutdown::a_run_ends_what_a_broken_one_left_open
            ops::a_local_call_saves_pending_changes_first_and_sees_the_live_document
            ops::a_handler_that_writes_moves_the_live_document_and_the_clients
            ops::the_caller_is_authorized_again_inside_the_leaders_transaction
            ops::a_non_leader_call_goes_through_the_queue_and_is_applied_exactly_once
            ops::without_a_leader_the_call_is_unavailable_after_the_deadline_and_is_never_applied_later
            ops::a_request_abandoned_while_the_leader_holds_it_is_never_applied
            ops::in_the_only_process_a_call_waits_for_the_start_and_queues_nothing
            ops::an_uncertain_commit_retires_the_actor_and_the_next_call_loads_the_truth
            ops::an_unknown_kind_is_refused_and_a_missing_document_is_not_found
            ops::old_request_rows_are_deleted_and_recent_ones_kept
            hooks::the_document_hook_repairs_on_load_and_after_updates_and_the_repair_is_flushed
            hooks::after_flush_runs_in_the_flush_transaction_and_a_failure_rolls_it_back
            hooks::a_document_that_never_rests_is_saved_all_the_time
        }
    };
}

macro_rules! run_each {
    (() ; $($module:ident :: $name:ident)*) => {
        /// Every scenario with its name (`module::name`).
        #[must_use]
        pub fn scenarios() -> Vec<(&'static str, Scenario)> {
            vec![$((
                concat!(stringify!($module), "::", stringify!($name)),
                (|h| Box::pin($module::$name(h))) as Scenario,
            )),*]
        }
    };
}
crate::contract_scenarios!(run_each,);

/// Runs every scenario, one after the other, each on a fresh wrapt from `make`. Panics (with
/// the scenario's name on stderr) at the first failure.
pub async fn run_all<H, F, Fut>(mut make: F)
where
    H: Wrapt,
    F: FnMut() -> Fut,
    Fut: Future<Output = H>,
{
    for (name, scenario) in scenarios() {
        tracing::info!(scenario = name, "contract scenario");
        let wrapt = make().await;
        scenario(&wrapt).await;
    }
}

/// One `#[tokio::test]` per scenario, each on a fresh wrapt from `$make`, an `async fn()` that
/// returns a [`Wrapt`](crate::contract::Wrapt). Put it at the top level of an integration
/// test file; the test crate needs `tokio` with the `macros` and `rt-multi-thread` features.
#[macro_export]
macro_rules! contract_tests {
    ($make:path) => {
        $crate::contract_scenarios!($crate::__contract_tests_impl, $make);
    };
}

/// Expands to one test per scenario.
#[macro_export]
#[doc(hidden)]
macro_rules! __contract_tests_impl {
    (($make:path) ; $($module:ident :: $name:ident)*) => {$(
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn $name() {
            let wrapt = $make().await;
            $crate::contract::$module::$name(&wrapt).await;
        }
    )*};
}

/// One `#[tokio::test]` per socket scenario, each on a fresh wrapt from `$make`, an
/// `async fn()` that returns a [`SocketWrapt`](crate::contract::socket::SocketWrapt).
#[macro_export]
macro_rules! contract_socket_tests {
    ($make:path) => {
        $crate::__contract_tests_impl! {
            ($make) ;
            socket::two_clients_converge_through_the_leader_and_equal_the_stored_state
            socket::a_viewers_updates_are_dropped_while_it_still_receives_updates
            socket::a_role_downgrade_mid_session_makes_it_read_only_and_losing_access_closes_it
            socket::joining_an_unreadable_or_trashed_or_missing_document_is_closed_not_found
            socket::a_client_that_stops_reading_is_closed_with_4008_and_converges_after_reconnecting
            socket::the_moves_freeze_closes_open_sockets_and_refuses_later_updates
        }
    };
}
