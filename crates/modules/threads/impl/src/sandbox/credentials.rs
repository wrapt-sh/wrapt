//! `GET /sandbox/{id}/credentials` (group GR): the agent token, the
//! owner's harness credentials and the GitHub installation token for threadd, delivered through
//! the control plane.
//!
//! The VM is a regular dev machine with internet access; no egress tier injects tokens. The core
//! mints a fresh short-lived agent token for the thread's live grant on every call and hands out
//! the credentials the thread's **pinned** harnesses declare (`credential_reqs`, OS7d-1), keyed
//! `<harness>.<id>` in `credentials`. Each is the **personal** one of `threads.thread.owner_id`
//! (the starter, or the loop's owner for a loop run) and no one else's; there is no shared
//! fallback. A loop run gets one only when its version declares the provider. Two credentials that
//! fill the same environment variable are refused (`credential_conflict`).
//! Everything goes to threadd's **memory or tmpfs only**: never the workspace volume, never a
//! snapshot (AG6c implements the VM side). The answer is `Cache-Control: no-store`; the delivery
//! is audited as `threads.credentials.delivered` without content (`credentials_owner` names
//! whose credentials were delivered).
//!
//! Handover fence: the delivery transaction re-reads the thread's owner and the
//! sandbox generation. A changed generation answers `StaleGeneration`; a changed owner answers the
//! retryable `ScrubPending` (relayed to the guest as `unavailable`: it keeps its current
//! credentials and asks again), so a handover landing mid-call never sends the old owner's key to
//! the new owner's machine and a late reply never makes the guest drop the new owner's
//! credentials.
//! The generation is not bumped by a handover: the running driver keeps its generation across
//! `restart_driver`, and its command poll, seat and event calls are fenced by it.

use std::collections::BTreeMap;

use secrecy::ExposeSecret;
use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::{RetryPolicy, retry_tx};
use wrapt_events::{AuditCategory, AuditDraft, AuditOutcome, audit};
use wrapt_identity::IdentityError;
use wrapt_integrations_api::{RepoTokenOutcome, RepoTokenRequest};
use wrapt_threads_api::ThreadsError;
use wrapt_threads_api::internal::{
    AgentCredential, CredentialsQuery, DeliveredCredential, GithubCredential, InternalErrorCode,
    SandboxCredentials, SeatSecret,
};

use super::{InternalError, fence, locate, number_of, system};
use crate::credential_reqs::{Requirement, deliverable};
use crate::service::{Failure, unavailable};
use crate::thread_repositories;
use crate::{SCHEMA, ThreadsDeps};

/// The agent token and the credentials a sandbox's thread may use.
///
/// # Errors
/// `NotFound` (unknown sandbox); `StaleGeneration`; `ScrubPending` (the thread's owner changed
/// while the key was being chosen: retry); `GrantRevoked` (no live grant: revoked,
/// expired, from an old epoch, agents frozen, or never issued); `Unavailable`.
pub async fn credentials(
    deps: &ThreadsDeps,
    sandbox: &str,
    query: &CredentialsQuery,
) -> Result<SandboxCredentials, InternalError> {
    number_of(sandbox)?;
    let cx = system(deps);
    // The fence, the owner and the credentials the thread may receive, in one read.
    let (thread_id, key, wanted, owner, repositories, restricted) = {
        let sandbox = sandbox.to_owned();
        let generation = query.generation;
        retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
            let sandbox = sandbox.clone();
            let cx = cx.clone();
            let deps = deps.clone();
            Box::pin(async move {
                let (row, sb) = locate(tx, &sandbox, false).await?;
                fence(&sb, generation)?;
                // The credentials the thread's pinned harnesses declare, and for a loop run only
                // those whose provider its version declares (review B2, integration_blocked).
                let wanted = deliverable(tx, &deps, &cx, row.id).await?;
                let owner = row.owner_id;
                let repositories = thread_repositories(tx, row.id).await?;
                // D3 (ADR-0057 control 6): read here, never cached; the delivery transaction
                // re-reads it. Restricted means a non-empty classification.
                let restricted = !row.class_set()?.is_empty();
                Ok::<_, Failure>((row.id, row.key(), wanted, owner, repositories, restricted))
            })
        })
        .await
        .map_err(ThreadsError::from)?
    };

    let session = match deps
        .identity
        .agent_grants()
        .sandbox_session(&cx, sandbox)
        .await
    {
        Ok(session) => session,
        // Never issued, revoked, expired, old epoch or frozen: there is no live grant.
        Err(IdentityError::NotFound | IdentityError::GrantRevoked) => {
            return Err(InternalError::new(
                InternalErrorCode::GrantRevoked,
                "the sandbox has no live agent grant",
            ));
        }
        Err(error) => {
            tracing::warn!(%error, "an agent token could not be minted");
            return Err(ThreadsError::Unavailable.into());
        }
    };
    let now = deps.clock.now();
    let refresh_after = half_way(now, session.expires_at);
    // Two credentials that fill the same variable would overwrite each other in the guest.
    if let Some((var, a, b)) = env_collision(&wanted) {
        return Err(InternalError::new(
            InternalErrorCode::CredentialConflict,
            format!("the credentials {a} and {b} both fill the environment variable {var}"),
        ));
    }
    let mut credentials = BTreeMap::new();
    for requirement in wanted {
        match deps
            .personal_credentials
            .credential_of(&cx, &requirement.provider, owner)
            .await
        {
            Ok(Some(k)) => {
                credentials.insert(
                    requirement.key,
                    DeliveredCredential {
                        provider: requirement.provider,
                        token: SeatSecret::new(k.token.expose_secret()),
                        base_url: k.base_url,
                        env: requirement.env,
                    },
                );
            }
            Ok(None) => {}
            // Never the key; the agent token is delivered all the same.
            Err(error) => {
                tracing::warn!(%error, thread = %key, credential = %requirement.key, "the owner's credential could not be read");
            }
        }
    }
    let (github, github_denied, github_public_read_only) =
        github_credential(deps, &cx, &key, repositories, restricted, now).await;

    let delivered_ids: Vec<String> = credentials.keys().cloned().collect();
    // Whose credentials went out: the person who owns the thread now.
    let credentials_owner = (!delivered_ids.is_empty()).then(|| owner.to_string());
    let delivered_github = github.is_some();
    let generation = query.generation;
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let key = key.clone();
        let credentials_owner = credentials_owner.clone();
        let delivered_ids = delivered_ids.clone();
        Box::pin(async move {
            // The fence again, under a share lock on the thread row (a handover completes under
            // its exclusive lock): the owner and the generation must be what the key was
            // chosen for.
            let current = sqlx::query(
                "SELECT t.owner_id, t.classes, s.generation FROM threads.thread t
                 JOIN threads.sandbox s ON s.thread_id = t.id
                 WHERE t.id = $1 FOR SHARE OF t",
            )
            .bind(thread_id)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(ThreadsError::NotFound)?;
            let now_owner: Uuid = current.try_get("owner_id")?;
            let now_generation: i64 = current.try_get("generation")?;
            if i64::try_from(generation).ok() != Some(now_generation) {
                return Err(ThreadsError::StaleGeneration.into());
            }
            if now_owner != owner {
                // A handover keeps the generation, so this is not `stale_generation` (the guest
                // deletes its credentials on that, and a late reply could remove the new
                // owner's). The retryable `scrub_pending` makes it keep them and ask again.
                return Err(ThreadsError::ScrubPending.into());
            }
            // D3: the classification can rise while the token is minted. A token minted
            // without the block must not reach a thread that is restricted now; the retry
            // mints under the flag (the guest keeps what it has and asks again).
            let now_classes: Vec<String> = current.try_get("classes")?;
            if !restricted && !now_classes.is_empty() {
                return Err(ThreadsError::ScrubPending.into());
            }
            let mut details = json!({
                "generation": generation,
                "github": delivered_github,
                "credentials": delivered_ids,
            });
            if let (Some(owner), Some(map)) = (&credentials_owner, details.as_object_mut()) {
                map.insert("credentials_owner".to_owned(), json!(owner));
            }
            audit::record(
                tx,
                AuditDraft::new(
                    AuditCategory::SensitiveRead,
                    "threads.credentials.delivered",
                    AuditOutcome::Success,
                )
                .subject(key.parse().map_err(unavailable)?, thread_id)
                .details(details),
            )
            .await?;
            Ok::<_, Failure>(())
        })
    })
    .await
    .map_err(ThreadsError::from)?;

    // Second layer of F2-1: events and archives this sandbox posts are redacted of these.
    super::redact::learn(sandbox, &session.token);
    for c in credentials.values() {
        super::redact::learn(sandbox, c.token.expose());
    }
    if let Some(g) = &github {
        super::redact::learn(sandbox, g.token.expose());
    }

    Ok(SandboxCredentials {
        agent: AgentCredential {
            grant_id: session.grant_id.to_string(),
            token: SeatSecret::new(session.token.clone()),
            expires_at: session.expires_at,
            refresh_after,
        },
        github,
        github_denied,
        github_public_read_only,
        credentials,
    })
}

/// An environment variable two of the credentials fill, with their keys; `None` when no variable
/// is shared. Deterministic: the first variable in name order.
fn env_collision(wanted: &[Requirement]) -> Option<(String, String, String)> {
    let mut seen: BTreeMap<&str, &str> = BTreeMap::new();
    let mut found: Option<(String, String, String)> = None;
    for r in wanted {
        for var in r.env.keys() {
            if let Some(first) = seen.insert(var, &r.key) {
                let candidate = (var.clone(), first.to_owned(), r.key.clone());
                if found.as_ref().is_none_or(|f| candidate.0 < f.0) {
                    found = Some(candidate);
                }
            }
        }
    }
    found
}

/// The GitHub installation token for the thread's repositories and the repositories no
/// installation covers. Never fails: without an App, with an integrations error or without
/// repositories the credential is `None` (a warning is logged, never the token) and the agent
/// token is delivered all the same, so public repositories keep working.
async fn github_credential(
    deps: &ThreadsDeps,
    cx: &Ctx,
    key: &str,
    repositories: Vec<String>,
    block_public_writes: bool,
    now: Timestamp,
) -> (Option<GithubCredential>, Vec<String>, Vec<String>) {
    if repositories.is_empty() {
        return (None, Vec::new(), Vec::new());
    }
    let request = RepoTokenRequest {
        repositories,
        purpose: key.to_owned(),
        block_public_writes,
    };
    match deps.github.thread_token(cx, &request).await {
        Ok(RepoTokenOutcome::Issued {
            token,
            expires_at,
            repositories,
            denied,
            public_read_only,
        }) => (
            Some(GithubCredential {
                token: SeatSecret::new(token.expose_secret()),
                expires_at,
                refresh_after: half_way(now, expires_at),
                repositories,
            }),
            denied,
            public_read_only,
        ),
        Ok(RepoTokenOutcome::Denied { denied }) => (None, denied, Vec::new()),
        // Only public repositories: no token, the list delivered.
        Ok(RepoTokenOutcome::NoWriteToken {
            denied,
            public_read_only,
        }) => (None, denied, public_read_only),
        // A revocation of one of the thread's tokens is pending: no token and no lists. The guest
        // drops its GitHub credential on this delivery; a later delivery refines it.
        Ok(RepoTokenOutcome::RevocationPending) => {
            tracing::info!(
                thread = key,
                "a GitHub token is withheld while a revocation is pending"
            );
            (None, Vec::new(), Vec::new())
        }
        Ok(RepoTokenOutcome::NotConfigured) => (None, Vec::new(), Vec::new()),
        Err(error) => {
            tracing::warn!(%error, thread = key, "a GitHub token could not be minted");
            (None, Vec::new(), Vec::new())
        }
    }
}

/// Half the time from `now` to `expires_at` (never before `now`).
fn half_way(now: Timestamp, expires_at: Timestamp) -> Timestamp {
    let (a, b) = (now.as_microsecond(), expires_at.as_microsecond());
    Timestamp::from_microsecond(a + (b - a).max(0) / 2).unwrap_or(expires_at)
}
