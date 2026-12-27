//! The console service's C15 privacy handler and registry entry (ADR-0019, plan D11 "console").
//!
//! No console table has a person column: tunnels, previews and recording bindings hold thread
//! and sandbox ids, and recordings hold terminal output (thread transcripts) keyed by thread.
//! The handler therefore finds and exports nothing and erases nothing by subject: Threads erases
//! a thread's recordings itself through
//! [`ConsoleService::purge_thread_recordings`](wrapt_console_api::ConsoleService). The age rule
//! `console.recordings` runs through the sweeper and skips threads under a legal hold.

use std::sync::Arc;

use async_trait::async_trait;
use wrapt_privacy_api::{
    Category, CategoryUse, Cutoffs, Enforcement, EraseAction, EraseMode, EraseReport, ExpireReport,
    ExportBundle, Finding, LegalBasis, Phase, PrivacyCtx, PrivacyEntry, PrivacyError,
    PrivacyHandler, Retention, RetentionRule, SubjectIdentifiers,
};

use crate::ConsoleService;

/// The module name of the entry.
pub const MODULE: &str = "console";

const RECORDING: &str = "console.recording";

/// The console registry entry: every table of the `console` schema, the recordings rule (with
/// `recordings_retention_days` as its default) and the handler.
#[must_use]
pub fn privacy_entry(handler: Arc<ConsolePrivacy>, recordings_retention_days: u32) -> PrivacyEntry {
    PrivacyEntry::new(MODULE)
        .phase(Phase::Source)
        .category(CategoryUse::new(
            Category::AgentTranscripts,
            "Replay and audit terminal sessions of threads: recorded terminal output and its upload keys",
            LegalBasis::LegitimateInterest,
            &["console.recording", "console.recording_upload"],
        ))
        .not_personal(&[
            "console.tunnel",
            "console.recording_binding",
            "console.preview",
        ])
        .rule(
            RetentionRule::new(
                "console.tunnel",
                Category::Work,
                "tunnel registrations of finished sandboxes",
                Retention::Days(365),
                Enforcement::ModuleJob(crate::retention_logs::KIND),
            )
            .hold_exempt("not an entity"),
        )
        .rule(
            RetentionRule::new(
                "console.preview",
                Category::Work,
                "exposed preview ports of finished sandboxes",
                Retention::Days(365),
                Enforcement::ModuleJob(crate::retention_logs::KIND),
            )
            .hold_exempt("not an entity"),
        )
        .rule(RetentionRule::new(
            "console.recordings",
            Category::AgentTranscripts,
            "terminal recording chunks and their objects",
            Retention::Days(recordings_retention_days),
            Enforcement::Sweeper,
        ))
        .handler(handler)
}

/// The privacy operations of the console service.
#[derive(Clone)]
pub struct ConsolePrivacy {
    service: ConsoleService,
}

impl std::fmt::Debug for ConsolePrivacy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConsolePrivacy").finish_non_exhaustive()
    }
}

impl ConsolePrivacy {
    /// The handler over the console service.
    #[must_use]
    pub fn new(service: ConsoleService) -> Self {
        Self { service }
    }

    fn system(cx: &PrivacyCtx) -> Result<(), PrivacyError> {
        if cx.ctx.principal().is_system() {
            Ok(())
        } else {
            Err(PrivacyError::Forbidden)
        }
    }
}

#[async_trait]
impl PrivacyHandler for ConsolePrivacy {
    fn module(&self) -> &'static str {
        MODULE
    }

    async fn find(
        &self,
        cx: &PrivacyCtx,
        _s: &SubjectIdentifiers,
    ) -> Result<Vec<Finding>, PrivacyError> {
        Self::system(cx)?;
        Ok(Vec::new())
    }

    async fn export(
        &self,
        cx: &PrivacyCtx,
        _s: &SubjectIdentifiers,
    ) -> Result<ExportBundle, PrivacyError> {
        Self::system(cx)?;
        Ok(ExportBundle::new(MODULE))
    }

    async fn erase(
        &self,
        cx: &PrivacyCtx,
        _s: &SubjectIdentifiers,
        _mode: EraseMode,
    ) -> Result<EraseReport, PrivacyError> {
        Self::system(cx)?;
        let mut report = EraseReport::new();
        report.add(
            RECORDING,
            EraseAction::Retained {
                reason: "erased per thread by the Threads handler".to_owned(),
            },
            0,
        );
        Ok(report)
    }

    async fn expire(
        &self,
        cx: &PrivacyCtx,
        cutoffs: &Cutoffs,
    ) -> Result<ExpireReport, PrivacyError> {
        Self::system(cx)?;
        let mut report = ExpireReport::new();
        if let Some(cutoff) = cutoffs.cutoff("console.recordings") {
            let held: Vec<uuid::Uuid> = cutoffs.holds.iter().collect();
            let deleted = self
                .service
                .purge_recordings(&cx.ctx, cutoff, &held)
                .await
                .map_err(|e| PrivacyError::Unavailable(e.code().to_owned()))?;
            report.add("console.recordings", RECORDING, deleted);
        }
        Ok(report)
    }
}
