//! The host's commands (OV4f Groups D and E, plan D11, D12): on a target `wrapt-server move
//! discard` and `wrapt-server move accept [--source-gone]`, and the construction of the target's
//! services without an app, which they and the fenced server share; on a source that moved
//! `wrapt-server move delete-fallback [--without-confirmation]` and
//! `wrapt-server move reopen [--target-never-served]`; on a new server that waits for a move
//! `wrapt-server move fingerprint` (ADR-0125 R1).

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use wrapt_relocation::protocol::{HostError, SourceAnswer, SourceProbe, TargetServices};

use super::serve::MiniRuntime;
use super::target::{MoveHooks, TargetHostImpl, embedded_max, runtime_services};
use crate::config::AppConfig;

/// `wrapt-server move fingerprint`: the line `fingerprint: XXXX-XXXX-XXXX` of the target key this
/// server signs a move's hello with, from its seal key and the hash its preset setup code armed
/// it with (`[identity] setup_token_sha256`). The computer that created the server asks the admin
/// for it before it connects.
///
/// # Errors
/// Without a usable seal key, or without a preset setup code.
pub fn fingerprint_line(config: &AppConfig) -> Result<String, String> {
    let seal = config
        .relocation
        .seal_key_required(config.env_name())
        .map_err(|e| format!("{e}: run `wrapt server upgrade` first"))?;
    let hash = config
        .identity
        .setup_token_sha256
        .as_deref()
        .and_then(|hex| wrapt_relocation::crypto::hex_decode(hex.trim()).ok())
        .and_then(|bytes| <[u8; 32]>::try_from(bytes.as_slice()).ok())
        .ok_or_else(|| {
            "This server is not waiting for a move, so it has no fingerprint.".to_owned()
        })?;
    let key = wrapt_relocation::crypto::Sealer::new(seal)
        .target_key(&wrapt_relocation::crypto::SetupKey::from_hash(hash))
        .map_err(|e| e.to_string())?;
    Ok(format!("fingerprint: {}", key.fingerprint()))
}

/// The runtime and the protocol services of a server that has no app: the fenced server and the
/// host commands. `hooks` are the seams (the restart signal, Group D2's pipeline and emptying).
///
/// Takes `[files]` out of `config` (the store is built from it).
///
/// # Errors
/// A message without credentials.
pub async fn host_services(
    config: &mut AppConfig,
    hooks: &MoveHooks,
) -> Result<(MiniRuntime, Arc<TargetServices>), String> {
    let runtime = MiniRuntime::open(config).await?;
    let development = config.env_name() == crate::config::DEVELOPMENT;
    let provision = crate::config::provisions_buckets_in(config.env_name());
    let files = crate::wiring::files_handle(
        config.files.take(),
        development,
        provision,
        &config.http,
        runtime.clock.clone(),
    )
    .await;
    let plan = wrapt_db::migrate::MigrationPlan::declared(std::iter::empty())
        .map_err(|e| e.to_string())?;
    let services = runtime_services(
        runtime.db.clone(),
        runtime.clock.clone(),
        &config.relocation,
        config.env_name(),
        TargetHostImpl {
            identity: runtime.identity.clone(),
            store: files.store.clone(),
            inventory: files.inventory.clone(),
            release: config.release.version.clone(),
            bucket_prefix: files.config.bucket_prefix.clone(),
            embedded: embedded_max(&plan),
            db: runtime.db.clone(),
            clock: runtime.clock.clone(),
            runner_links: super::target::runner_links_of(
                config.threads.pairing.core_url.as_deref(),
                config.server.sandbox_listen,
            ),
            plugins_dir: crate::services::plugins::default_store_dir().into(),
            files_dir: super::space::files_folder(&files.config),
            database_dir: config.relocation.database_dir.clone(),
        },
        hooks,
    );
    Ok((runtime, services))
}

/// The source probe over HTTP: `GET <origin>/api/v1/bootstrap`, the request the web app makes
/// first. A moved source answers `410 moved` with `moved_to`.
#[derive(Debug, Clone, Copy, Default)]
pub struct HttpSourceProbe;

#[async_trait]
impl SourceProbe for HttpSourceProbe {
    async fn probe(&self, origin: &str) -> SourceAnswer {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            let _ = rustls::crypto::ring::default_provider().install_default();
        });
        let Ok(client) = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .user_agent(wrapt_relocation::client::USER_AGENT)
            .build()
        else {
            return SourceAnswer::Unreachable;
        };
        let url = format!("{}/api/v1/bootstrap", origin.trim_end_matches('/'));
        let Ok(response) = client.get(url).send().await else {
            return SourceAnswer::Unreachable;
        };
        if response.status().as_u16() != 410 {
            return SourceAnswer::Serving;
        }
        let body: serde_json::Value = response.json().await.unwrap_or_default();
        let to = body
            .get("moved_to")
            .or_else(|| body.get("extensions").and_then(|e| e.get("moved_to")))
            .and_then(|v| v.as_str())
            .map(str::to_owned);
        SourceAnswer::Moved { to }
    }
}

fn describe(error: &HostError) -> String {
    error.to_string()
}

/// `move discard`: releases a receive that is not committed.
///
/// # Errors
/// A sentence for the operator.
pub async fn run_discard(services: &TargetServices) -> Result<Vec<String>, String> {
    wrapt_relocation::protocol::host_discard(services)
        .await
        .map_err(|e| describe(&e))?;
    Ok(vec![
        "The move was discarded and this server is a fresh instance again. A running server \
         restarts by itself; otherwise start `wrapt-server serve` and open the setup link it \
         prints."
            .to_owned(),
    ])
}

/// `move accept`: commits a ready copy after the source's own answer says it moved here.
///
/// # Errors
/// A sentence for the operator.
pub async fn run_accept(
    services: &TargetServices,
    probe: &dyn SourceProbe,
    source_gone: bool,
) -> Result<Vec<String>, String> {
    wrapt_relocation::protocol::host_accept(services, probe, source_gone)
        .await
        .map_err(|e| describe(&e))?;
    Ok(vec![
        "The copy was accepted and this server leaves its fence: restart it (a running fenced \
         server restarts by itself) and it serves the moved Wrapt."
            .to_owned(),
    ])
}

// ---- the moved source's commands ----

/// `move delete-fallback`: deletes the copy this computer keeps, now. Refuses before the new
/// server confirmed the move unless `without_confirmation`.
///
/// # Errors
/// A sentence for the operator.
pub async fn run_delete_fallback(
    tasks: &super::moved::AppMovedTasks,
    db: wrapt_db::Db,
    clock: Arc<dyn wrapt_core::time::Clock>,
    without_confirmation: bool,
) -> Result<Vec<String>, String> {
    let attempts = tasks.attempts(db, clock);
    wrapt_relocation::moved::delete_fallback_now(
        &attempts,
        tasks.retention().as_ref(),
        without_confirmation,
    )
    .await
    .map_err(|e| e.to_string())?;
    Ok(vec![
        "The copy of Wrapt kept on this computer was deleted. Only the note that it moved remains."
            .to_owned(),
    ])
}

/// `move reopen`: takes Wrapt back to this computer (plan D11). It needs complete
/// replay evidence, that is, proof that the new server never served: the new server's own answer
/// to an abort. It is refused after the new server confirmed the move or answers `committed`
/// (erasures made there cannot be replayed here); when the new server cannot be reached and never
/// confirmed, only with `target_never_served`, the operator's statement that it was destroyed
/// before it served anyone, which is recorded in the audit log and followed by the erasure replay
/// before anything serves. Only before the copy is deleted.
///
/// # Errors
/// A sentence for the operator.
pub async fn run_reopen(
    app: &crate::App,
    transports: &dyn wrapt_relocation::client::TransportFactory,
    target_never_served: bool,
) -> Result<Vec<String>, String> {
    use wrapt_relocation::moved::{AbortOutcome, send_abort};
    let platform = &app.platform;
    let attempts = platform.move_attempts();
    let marker = attempts
        .marker()
        .await
        .map_err(|e| e.to_string())?
        .ok_or("This Wrapt did not move to another server: there is nothing to reopen.")?;
    if marker.fallback_deleted_at.is_some() {
        return Err(
            "The copy kept here was already deleted, so Wrapt cannot be reopened on this computer."
                .to_owned(),
        );
    }
    if marker.commit_acked_at.is_some() {
        return Err(refusal_after_service());
    }
    let mut statement = false;
    match send_abort(&attempts, transports, marker.attempt).await {
        AbortOutcome::Aborted => {}
        AbortOutcome::Committed => return Err(refusal_after_service()),
        AbortOutcome::Unreachable if target_never_served => statement = true,
        AbortOutcome::Unreachable => {
            return Err(
                "The new server could not be reached, so it cannot confirm it never served. If it was \
                 destroyed before it served anyone, run this again with --target-never-served."
                    .to_owned(),
            );
        }
        AbortOutcome::Refused(code) => {
            return Err(format!(
                "The new server refused to give the move up ({code})."
            ));
        }
    }
    let mut lines = Vec::new();
    let cx = wrapt_core::Ctx::system("relocation.reopen", platform.clock.clone());
    if statement {
        platform
            .move_audit_public(
                "move.reopen_statement",
                serde_json::json!({
                    "attempt_id": marker.attempt.to_string(),
                    "statement": "target_never_served",
                }),
            )
            .await;
        // The new server may have been rebuilt from this bundle's data: replay the erasures the
        // ledger knows before anything serves (ADR-0019).
        // The queues the freeze paused must run for the worker; only the kinds the gate of a
        // moved server admits dispatch (privacy and the file sweep), and the unfreeze below
        // resumes the rest.
        for queue in ["privacy", "maintenance"] {
            let _ = app.jobs.resume_queue(&platform.db, &cx, queue).await;
        }
        let mut report = super::restore::FinishReport::default();
        let erased = super::plugins::with_programs(app, async |_| {
            super::restore::finish_erasures(app, &cx, &mut report).await
        });
        Box::pin(erased).await.map_err(|failure| {
                format!(
                    "The erasures could not be finished, so Wrapt was not reopened and stays moved: {}. \
                     Run the command again.",
                    failure.detail
                )
            })?;
        lines.push(format!(
            "{} erasure(s) replayed from the ledger.",
            report.replays_applied
        ));
    }
    let mut tx = attempts.begin_tx(&cx).await.map_err(|e| e.to_string())?;
    attempts
        .reopened_in(&mut tx, marker.attempt)
        .await
        .map_err(|e| e.to_string())?;
    let mut audit = wrapt_events::AuditDraft::new(
        wrapt_events::AuditCategory::Security,
        "move.reopened",
        wrapt_events::AuditOutcome::Success,
    )
    .details(serde_json::json!({
        "attempt_id": marker.attempt.to_string(),
        "evidence": if statement { "operator_statement" } else { "aborted" },
    }));
    audit.request_id = Some(cx.request_id());
    wrapt_events::audit::record(&mut tx, audit)
        .await
        .map_err(|e| e.to_string())?;
    tx.commit().await.map_err(|e| e.to_string())?;
    platform
        .move_freezer()
        .map_err(|_| "The freeze could not be undone.".to_owned())?
        .unfreeze(marker.attempt)
        .await
        .map_err(|e| format!("The freeze could not be undone: {e}"))?;
    platform.plugins_stay().await;
    // It gave the move up (or is gone): there is nothing to tell it.
    let _ = attempts
        .set_target_release_pending(marker.attempt, false)
        .await;
    lines.push(
        "Wrapt is open on this computer again. A running server restarts by itself; otherwise \
         start `wrapt-server serve`. Threads that were suspended by the move stay suspended."
            .to_owned(),
    );
    Ok(lines)
}

fn refusal_after_service() -> String {
    "The new server confirmed the move or already serves, so what was changed there cannot be replayed \
     here and Wrapt cannot be reopened on this computer. The copy kept here is only a backup from the \
     day of the move: restore it by hand and repeat the erasures made since (docs/self-hosting.md)."
        .to_owned()
}
