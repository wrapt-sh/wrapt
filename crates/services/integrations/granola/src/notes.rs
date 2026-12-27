//! [`GranolaNotes`]: the full note for the Meetings module (ADR-0047 section 5, D7).
//!
//! * Callers: system and service-account contexts only.
//! * The note is read with `include=transcript`. A `413` (a transcript too long to inline) falls
//!   back to the note without it (for the metadata and the summary) plus the transcript pages of
//!   100 lines, in order, at most [`ReadLimits::max_transcript_pages`].
//! * A note outside the connection's folder (its ancestors count) is `NotFound`, as is a note
//!   Granola does not serve (unshared, no summary yet). A deleted note, which a key with access
//!   to all workspace notes still gets (`deleted_at` set), is `NotFound` too.
//! * A rate limit during a read waits `min(retry_after, max_wait)` and retries the same request,
//!   keeping the pages already read, at most `max_waits` times. The whole read, requests and waits, has one deadline of
//!   `max_total`; when it or the waits run out the read is `ProviderUnavailable`.

use std::future::Future;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use wrapt_core::Ctx;
use wrapt_core::principal::PrincipalKind;
use wrapt_integrations_api::IntegrationsError;
use wrapt_integrations_api::domain::GranolaNotes;
use wrapt_integrations_api::granola::GranolaNoteRead;
use wrapt_integrations_api::sdk::{ConnCtx, ConnSelector, ConnectorError};

use crate::client::{TRANSCRIPT_PAGE_SIZE, Via, is_transcript_too_large};
use crate::config::GranolaConfig;
use crate::connector::{GranolaConnector, ReadLimits};
use crate::model::Note;

/// The waits one read has spent.
struct Pacer {
    limits: ReadLimits,
    waits: u32,
    /// The end of the whole read: its start plus `max_total`.
    deadline: Instant,
}

impl Pacer {
    fn new(limits: ReadLimits) -> Self {
        Self {
            limits,
            waits: 0,
            deadline: Instant::now() + limits.max_total,
        }
    }

    /// What is left of the read's budget.
    fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }

    /// Waits for a rate limit of `retry_after`; `false` when the read may not wait any more.
    async fn wait(&mut self, retry_after: std::time::Duration) -> bool {
        let pause = retry_after.min(self.limits.max_wait);
        if self.waits >= self.limits.max_waits || pause >= self.remaining() {
            return false;
        }
        self.waits += 1;
        tokio::time::sleep(pause).await;
        true
    }
}

/// The read ran out of its `max_total`: `ProviderUnavailable`, as exhausted waits are.
fn deadline_passed() -> ConnectorError {
    ConnectorError::Transient("the note read exceeded its deadline".to_owned())
}

/// How a read ends other than with a note.
enum Stop {
    NotFound,
    Error(IntegrationsError),
}

impl From<ConnectorError> for Stop {
    fn from(error: ConnectorError) -> Self {
        Self::Error(match error {
            ConnectorError::NotFound => return Self::NotFound,
            ConnectorError::RateLimited { .. }
            | ConnectorError::Unavailable { .. }
            | ConnectorError::Transient(_) => IntegrationsError::ProviderUnavailable,
            ConnectorError::Unauthorized
            | ConnectorError::InvalidGrant(_)
            | ConnectorError::Revoked(_) => {
                IntegrationsError::ProviderRejected("api_key_rejected".to_owned())
            }
            ConnectorError::Permanent { code, .. } => {
                tracing::warn!(%code, "integrations: Granola refused a note read");
                IntegrationsError::ProviderRejected(if code == "bad_response" {
                    code
                } else {
                    "request_refused".to_owned()
                })
            }
            _ => IntegrationsError::Internal,
        })
    }
}

impl GranolaConnector {
    /// `op`, retried after rate limits within the pacer's allowance.
    async fn paced<T, F, Fut>(pacer: &mut Pacer, mut op: F) -> Result<T, ConnectorError>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<T, ConnectorError>>,
    {
        loop {
            let remaining = pacer.remaining();
            if remaining.is_zero() {
                return Err(deadline_passed());
            }
            // One deadline for the whole read: a slow request is cut off with the budget.
            let Ok(result) = tokio::time::timeout(remaining, op()).await else {
                return Err(deadline_passed());
            };
            match result {
                Err(ConnectorError::RateLimited { retry_after }) => {
                    if !pacer.wait(retry_after).await {
                        return Err(ConnectorError::RateLimited { retry_after });
                    }
                }
                other => return other,
            }
        }
    }

    /// The note with its whole transcript (inline, or by pages after a `413`).
    async fn read_note(&self, via: &Via<'_>, folder_id: &str, id: &str) -> Result<Note, Stop> {
        let mut pacer = Pacer::new(self.limits);
        let client = &self.client;
        let inline = Self::paced(&mut pacer, || client.get_note(via, id, true)).await;
        let note = match inline {
            Ok(note) => {
                check_readable(&note, folder_id)?;
                return Ok(note);
            }
            Err(e) if is_transcript_too_large(&e) => {
                Self::paced(&mut pacer, || client.get_note(via, id, false)).await?
            }
            Err(e) => return Err(e.into()),
        };
        // Check the scope before spending up to 500 requests on the transcript.
        check_readable(&note, folder_id)?;
        let mut note = note;
        let mut lines = Vec::new();
        let mut cursor: Option<String> = None;
        let mut pages = 0_usize;
        loop {
            if pages >= self.limits.max_transcript_pages {
                return Err(Stop::Error(IntegrationsError::ProviderRejected(
                    "transcript_too_long".to_owned(),
                )));
            }
            let at = cursor.clone();
            let page = Self::paced(&mut pacer, || {
                client.get_transcript_page(via, id, at.as_deref(), Some(TRANSCRIPT_PAGE_SIZE))
            })
            .await?;
            pages += 1;
            lines.extend(page.transcript);
            match page.cursor.filter(|_| page.has_more) {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        note.transcript = Some(lines);
        Ok(note)
    }
}

/// `NotFound` for a deleted note (a key that sees all workspace notes still gets it) or one
/// outside the folder; the folder check follows the ancestors Granola lists.
fn check_readable(note: &Note, folder_id: &str) -> Result<(), Stop> {
    if note.deleted_at.is_some() {
        return Err(Stop::NotFound);
    }
    check_folder(note, folder_id)
}

/// `NotFound` unless the note is in the folder (or a subfolder: Granola lists the ancestors).
fn check_folder(note: &Note, folder_id: &str) -> Result<(), Stop> {
    if note
        .folder_membership
        .iter()
        .any(|f| f.id.eq_ignore_ascii_case(folder_id))
    {
        Ok(())
    } else {
        Err(Stop::NotFound)
    }
}

/// An id that is safe as one path segment.
fn is_plain_id(id: &str) -> bool {
    !id.is_empty() && id != "." && id != ".." && !id.contains(['/', '\\', '?', '#', '%'])
}

#[async_trait]
impl GranolaNotes for GranolaConnector {
    async fn note(&self, cx: &Ctx, note_id: &str) -> Result<GranolaNoteRead, IntegrationsError> {
        if !matches!(
            cx.principal().kind,
            PrincipalKind::System | PrincipalKind::ServiceAccount
        ) {
            return Err(IntegrationsError::Forbidden);
        }
        let Some(host) = self.host.get() else {
            return Ok(GranolaNoteRead::NotConfigured);
        };
        let Some(conn): Option<ConnCtx> = host
            .conn_ctx(cx, "granola", ConnSelector::FirstActive)
            .await?
        else {
            return Ok(GranolaNoteRead::NotConfigured);
        };
        let config = GranolaConfig::parse(&conn.connection.config).map_err(|reason| {
            tracing::error!(
                reason,
                "integrations: the Granola connection has a bad config"
            );
            IntegrationsError::Internal
        })?;
        if !is_plain_id(note_id) {
            return Ok(GranolaNoteRead::NotFound);
        }
        let via = Via::of(&self.base, &conn);
        match self.read_note(&via, &config.folder_id, note_id).await {
            Ok(note) => match note.into_domain().map_err(Stop::from) {
                Ok(note) => Ok(GranolaNoteRead::Found(Box::new(note))),
                Err(Stop::NotFound) => Ok(GranolaNoteRead::NotFound),
                Err(Stop::Error(e)) => Err(e),
            },
            Err(Stop::NotFound) => Ok(GranolaNoteRead::NotFound),
            Err(Stop::Error(e)) => Err(e),
        }
    }
}
