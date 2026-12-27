//! `[retention]`: how long each growth table keeps its rows (retention plan D1 to D6, D8).
//!
//! Every key is a number of days. **`0` means keep**: the module's housekeeping job skips that
//! table. The defaults are the owner-approved horizons of the plan's authoritative map. A self-hoster may
//! lengthen or shorten any of them in `config/<env>.toml` or with
//! `WRAPT__RETENTION__<KEY>=<days>`.
//!
//! A key that no file sets is `0`, keep: an older or custom `default.toml` without this section
//! never switches a deletion on. The shipped `config/default.toml` lists every key with the
//! approved value (`RetentionConfig::approved`, which a test compares with the file).
//!
//! This section only carries the numbers. Deleting is each module's own job on its own tables
//! (ADR-0002), through `wrapt_db::retention`, which turns a number of days into a cutoff and
//! deletes in small batches. Nothing here deletes anything.
//!
//! Key names are `<schema>_<table>_days`; a purge of soft-deleted content ends in `_trash_days`.

use serde::{Deserialize, Serialize};

macro_rules! retention_config {
    ($( $(#[$doc:meta])* $key:ident = $default:literal ),+ $(,)?) => {
        /// `[retention]`. Days per table; `0` (and an absent key) keeps the rows. See the module
        /// documentation.
        #[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
        #[serde(default, deny_unknown_fields)]
        pub struct RetentionConfig {
            $( $(#[$doc])* pub $key: u32, )+
        }

        impl Default for RetentionConfig {
            /// Every horizon 0: keep. A key a file leaves out keeps its rows (plan rule 6);
            /// only the shipped `config/default.toml` carries the approved horizons.
            fn default() -> Self {
                Self { $( $key: 0, )+ }
            }
        }

        impl RetentionConfig {
            /// The owner-approved horizons (2026-12-03): the values `config/default.toml` ships.
            #[must_use]
            pub fn approved() -> Self {
                Self { $( $key: $default, )+ }
            }

            /// Every key with its value, in declaration order.
            #[must_use]
            pub fn entries(&self) -> Vec<(&'static str, u32)> {
                vec![ $( (stringify!($key), self.$key), )+ ]
            }
        }
    };
}

retention_config! {
    // D1, job-like rows: 30 days.
    /// `jobs.workflow_run` with its steps and signals.
    jobs_workflow_run_days = 30,
    /// `files.ingest_attempt`.
    files_ingest_attempt_days = 30,
    /// `analytics.collector_seen`.
    analytics_collector_seen_days = 30,
    /// `experiments.tool_request`.
    experiments_tool_request_days = 30,
    /// `notes.create_request`.
    notes_create_request_days = 30,

    // D1, resolved failures and bookkeeping: 90 days.
    /// `events.dead_letter`, resolved rows only.
    events_dead_letter_days = 90,
    /// `revenue.stripe_event`.
    revenue_stripe_event_days = 90,
    /// `revenue.fetch_request`, served rows only.
    revenue_fetch_request_days = 90,
    /// `analytics.archive_ledger`, confirmed rows (the latest hour stays).
    analytics_archive_ledger_days = 90,
    /// `analytics.archive_missing`, loaded rows only.
    analytics_archive_missing_days = 90,
    /// `analytics.archive_pod`, closed or repaired rows only.
    analytics_archive_pod_days = 90,
    /// `web.company_visit_day`.
    web_company_visit_day_days = 90,
    /// `crm.feed_event`, past the event replay bound.
    crm_feed_event_days = 90,
    /// `crm.web_day_asof`, past the event replay bound.
    crm_web_day_asof_days = 90,
    /// `audit.processed_event`, past the event replay bound.
    audit_processed_event_days = 90,

    // D1, 180 days.
    /// `campaigns.import_run`.
    campaigns_import_run_days = 180,
    /// `analytics.tracking_alert`, resolved alerts only.
    analytics_tracking_alert_days = 180,
    /// `web.tracking_alert`, resolved alerts only.
    web_tracking_alert_days = 180,
    /// `threads.pool_lease`, released leases only.
    threads_pool_lease_days = 180,
    /// `threads.processed_event`, non-feed markers only.
    threads_processed_event_days = 180,

    // D1, evidence and history: 365 days.
    /// `privacy.sweep`.
    privacy_sweep_days = 365,
    /// `console.tunnel`.
    console_tunnel_days = 365,
    /// `console.preview`.
    console_preview_days = 365,
    /// `crm.match_decision`.
    crm_match_decision_days = 365,
    /// `web.session_rebuild`.
    web_session_rebuild_days = 365,
    /// `analytics.dedupe_rate`.
    analytics_dedupe_rate_days = 365,
    /// `analytics.usage_summary_day`.
    analytics_usage_summary_day_days = 365,

    // D2, credentials and sessions that are already dead.
    /// `identity.session`, after it ended.
    identity_session_days = 30,
    /// `identity.cli_login`, after it ended.
    identity_cli_login_days = 30,
    /// `identity.pat`, after it expired or was revoked.
    identity_pat_days = 180,
    /// `identity.agent_grant`, after it ended.
    identity_agent_grant_days = 90,
    /// `threads.pool_credential` ciphertext, after the credential was removed.
    threads_pool_credential_days = 30,
    /// `shell.push_vapid_key`, after it was replaced.
    shell_push_vapid_key_days = 30,

    // D3, soft-deleted content: how long the trash keeps it.
    /// A trashed `threads.thread`, with its children.
    threads_thread_trash_days = 30,
    /// A trashed `crm.person`.
    crm_person_trash_days = 30,

    // D4, histories nobody reads.
    /// `loops.run` with its outputs and events.
    loops_run_days = 365,
    /// `notes.version`, older than the current version.
    notes_version_days = 90,
    /// `shell.inbox_occurrence`, detached rows only.
    shell_inbox_occurrence_days = 90,
    /// `experiments.result_snapshot`, interim rows of an experiment finished this long ago;
    /// decision-grade and decision-referenced rows and the latest per phase and kind stay.
    experiments_result_snapshot_days = 365,
    /// `experiments.payload`; the latest row of a test stays.
    experiments_payload_days = 90,
    /// `campaigns.ad_spend_day`, superseded rows only.
    campaigns_ad_spend_day_days = 365,
    /// `campaigns.ad_reach_window`, superseded rows only.
    campaigns_ad_reach_window_days = 365,
    /// `ai.call`, after its daily summary row exists.
    ai_call_days = 30,

    // D6, privacy remainders.
    /// `meetings.calendar_event`, unlinked, after `ends_at`.
    meetings_calendar_event_days = 180,
}

impl RetentionConfig {
    /// The upper bound a horizon may have: 100 years. A larger value is a typing error, and
    /// `wrapt_db::retention` refuses it rather than computing a cutoff before the calendar.
    pub const MAX_DAYS: u32 = 36_500;

    /// The keys whose value is above [`Self::MAX_DAYS`].
    #[must_use]
    pub fn out_of_range(&self) -> Vec<&'static str> {
        self.entries()
            .into_iter()
            .filter(|(_, days)| *days > Self::MAX_DAYS)
            .map(|(key, _)| key)
            .collect()
    }
}
