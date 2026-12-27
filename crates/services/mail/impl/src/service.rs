//! The in-process email service; jobs are bound late and held weakly.

use std::{
    sync::{Arc, OnceLock, RwLock},
    time::Duration,
};

use serde_json::json;
use wrapt_core::{
    Actor, Ctx,
    actor::ActorKind,
    principal::{Principal, SYSTEM_USER_ID},
    time::Clock,
};
use wrapt_db::{Db, Tx};
use wrapt_jobs::{JobDraft, Jobs, WeakJobs};
use wrapt_mail_api::{
    Delivered, Delivery, EmailError, EmailId, EmailMessage, EmailReceipt, EmailSender, EmailView,
    Mailbox,
};

use crate::{
    MailConfig, SCHEMA, SesTransport, SmtpTransport, Transport, TransportKind,
    attempt::{self, AttemptOutcome, SendTiming},
    repo,
    state::{Candidate, ConfigSource, FILE_GENERATION, MailState, REFRESH_TTL_SECS, Reconfigured},
};

/// The transport `config` selects; `None` when mail is disabled.
fn transport_for(config: &MailConfig) -> Result<Option<Arc<dyn Transport>>, MailBuildError> {
    if !config.is_enabled() {
        return Ok(None);
    }
    let from = config
        .from_mailbox()
        .map_err(|_| MailBuildError { field: "from" })?
        .ok_or(MailBuildError { field: "from" })?;
    Ok(Some(match config.transport {
        TransportKind::Disabled => return Ok(None),
        TransportKind::Smtp => {
            let smtp = config
                .smtp
                .as_ref()
                .ok_or(MailBuildError { field: "smtp" })?;
            Arc::new(SmtpTransport::new(smtp, from).map_err(|_| MailBuildError { field: "smtp" })?)
        }
        TransportKind::Ses => {
            let ses = config.ses.as_ref().ok_or(MailBuildError { field: "ses" })?;
            Arc::new(SesTransport::new(ses, from))
        }
    }))
}

/// Whether `config` can build its transport and sender (no network I/O), so a caller can refuse a
/// configuration before it stores anything.
///
/// # Errors
/// The field-only error [`Mail::reconfigure`] would return.
pub fn verify_buildable(config: &MailConfig) -> Result<(), MailBuildError> {
    let transport = transport_for(config)?;
    checked_parts(config, transport).map(|_| ())
}

/// Invalid construction settings. Only a field name is retained, never a setting's value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid mail configuration: {field}")]
pub struct MailBuildError {
    /// The missing or invalid field.
    pub field: &'static str,
}

/// State shared with handlers. It owns no jobs handle or service handle.
#[derive(Clone)]
pub struct MailCore(pub(crate) Arc<Core>);

impl MailCore {
    pub(crate) fn snapshot(&self) -> Arc<MailState> {
        self.0.snapshot()
    }

    pub(crate) async fn refresh_if_stale(&self) {
        self.0.refresh_if_stale().await;
    }
}

pub(crate) struct Core {
    pub(crate) db: Db,
    pub(crate) clock: Arc<dyn Clock>,
    state: RwLock<Arc<MailState>>,
    /// Serialises fetch, build and install, so an older candidate cannot finish after a newer.
    install: tokio::sync::Mutex<()>,
    source: RwLock<Option<Arc<dyn ConfigSource>>>,
    /// Microsecond timestamp of the last source fetch (`None`: never).
    last_fetch: std::sync::Mutex<Option<i64>>,
}

impl Core {
    pub(crate) fn snapshot(&self) -> Arc<MailState> {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn is_due(&self) -> bool {
        let now = self.clock.now().as_microsecond();
        let last = *self
            .last_fetch
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        !last.is_some_and(|last| now >= last && now - last < REFRESH_TTL_SECS * 1_000_000)
    }

    /// Install a candidate under the mutex; a lower generation is ignored.
    fn install_locked(
        &self,
        generation: u64,
        config: MailConfig,
        transport: Result<Option<Arc<dyn Transport>>, MailBuildError>,
    ) -> Result<Reconfigured, MailBuildError> {
        if generation < self.snapshot().generation() {
            return Ok(Reconfigured::Stale);
        }
        let (from, transport) = checked_parts(&config, transport?)?;
        *self
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Arc::new(MailState::new(config, from, transport, generation));
        Ok(Reconfigured::Installed)
    }

    /// Follow the injected source at most once per TTL. Failures and silence keep the state.
    pub(crate) async fn refresh_if_stale(&self) {
        let source = self
            .source
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let Some(source) = source else { return };
        if !self.is_due() {
            return;
        }
        let _guard = self.install.lock().await;
        // A concurrent refresh may have finished while this one waited for the mutex.
        if !self.is_due() {
            return;
        }
        *self
            .last_fetch
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(self.clock.now().as_microsecond());
        let candidate = match tokio::time::timeout(Duration::from_secs(3), source.fetch()).await {
            Ok(Ok(Some(candidate))) => candidate,
            Ok(Ok(None)) => return,
            Ok(Err(_)) | Err(_) => {
                tracing::warn!("mail configuration refresh failed; keeping the current state");
                return;
            }
        };
        // The same generation is the same configuration: nothing to rebuild.
        if candidate.generation == self.snapshot().generation() {
            return;
        }
        let transport = transport_for(&candidate.config);
        if let Err(error) = self.install_locked(candidate.generation, candidate.config, transport) {
            tracing::warn!(
                field = error.field,
                "mail configuration refresh was refused"
            );
        }
    }
}

type Parts = (Option<Mailbox>, Option<Arc<dyn Transport>>);

/// The sender and transport an enabled configuration needs; disabled configurations drop both.
fn checked_parts(
    config: &MailConfig,
    transport: Option<Arc<dyn Transport>>,
) -> Result<Parts, MailBuildError> {
    let from = config
        .from_mailbox()
        .map_err(|_| MailBuildError { field: "from" })?;
    if !config.is_enabled() {
        return Ok((from, None));
    }
    if from.is_none() {
        return Err(MailBuildError { field: "from" });
    }
    if transport.is_none() {
        return Err(MailBuildError { field: "transport" });
    }
    Ok((from, transport))
}

/// Email delivery with one stored record per key and a weak, late-bound jobs handle.
#[derive(Clone)]
pub struct Mail {
    core: MailCore,
    jobs: Arc<OnceLock<WeakJobs>>,
}

impl Mail {
    /// Construct with an injected transport, requiring it and a valid sender when enabled.
    ///
    /// # Errors
    /// A field-only error for a missing transport or invalid/missing sender.
    pub fn new(
        db: Db,
        clock: Arc<dyn Clock>,
        config: MailConfig,
        transport: Option<Arc<dyn Transport>>,
    ) -> Result<Self, MailBuildError> {
        let (from, transport) = checked_parts(&config, transport)?;
        // An enabled file configuration is authoritative: no candidate can replace it. A
        // disabled one has nothing to defend, so stored settings may take over.
        let generation = if config.is_enabled() {
            FILE_GENERATION
        } else {
            0
        };
        Ok(Self {
            core: MailCore(Arc::new(Core {
                db,
                clock,
                state: RwLock::new(Arc::new(MailState::new(
                    config, from, transport, generation,
                ))),
                install: tokio::sync::Mutex::new(()),
                source: RwLock::new(None),
                last_fetch: std::sync::Mutex::new(None),
            })),
            jobs: Arc::new(OnceLock::new()),
        })
    }

    /// Construct the configured SMTP or SES transport, or a disabled service.
    ///
    /// # Errors
    /// A field-only error for invalid sender, absent SMTP settings or transport construction.
    pub fn from_config(
        db: Db,
        clock: Arc<dyn Clock>,
        config: &MailConfig,
    ) -> Result<Self, MailBuildError> {
        let transport = transport_for(config)?;
        let owned = config.duplicate();
        Self::new(db, clock, owned, transport)
    }

    /// Bind the composition's jobs registry. Later calls leave the first binding in place.
    pub fn bind_jobs(&self, jobs: &Jobs) {
        let _ = self.jobs.set(jobs.downgrade());
    }

    /// The object-safe email contract for callers and their job handlers.
    #[must_use]
    pub fn sender(&self) -> Arc<dyn EmailSender> {
        Arc::new(self.clone())
    }

    /// A sender that holds the service weakly: once every [`Mail`] clone is dropped its calls
    /// return `Unavailable("mail")` and the transport is released.
    ///
    /// For a holder that may outlive the composition or sit in a reference cycle (a late-bound
    /// cell held by consumers); `sender()` stays the default for job handlers.
    #[must_use]
    pub fn weak_sender(&self) -> Arc<dyn EmailSender> {
        Arc::new(WeakMail {
            core: Arc::downgrade(&self.core.0),
            jobs: self.jobs.clone(),
        })
    }

    /// Whether the service is alive and enabled, asked through a weak handle: it never keeps the
    /// service or its transport alive, and answers `false` once the service is dropped.
    #[must_use]
    pub fn weak_availability(&self) -> Arc<dyn Fn() -> bool + Send + Sync> {
        let core = Arc::downgrade(&self.core.0);
        Arc::new(move || {
            core.upgrade()
                .is_some_and(|core| core.snapshot().is_enabled())
        })
    }

    /// A handle that does not keep the service alive, for a hook that lives inside something the
    /// service's owner also holds (a settings change hook).
    #[must_use]
    pub fn downgrade(&self) -> WeakMailHandle {
        WeakMailHandle(WeakMail {
            core: Arc::downgrade(&self.core.0),
            jobs: self.jobs.clone(),
        })
    }

    /// Delivery-only state, safe to keep in mail's own handlers without a reference cycle.
    #[must_use]
    pub fn core(&self) -> MailCore {
        self.core.clone()
    }

    /// The current delivery state: settings, sender and transport. Hold it for one operation.
    #[must_use]
    pub fn snapshot(&self) -> Arc<MailState> {
        self.core.0.snapshot()
    }

    /// Whether the current state delivers mail.
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.snapshot().is_enabled()
    }

    /// Replace the state with `candidate`, building its transport first. A candidate whose
    /// generation is lower than the installed one is ignored ([`Reconfigured::Stale`]).
    ///
    /// # Errors
    /// A field-only error when the transport cannot be built; the old state stays.
    pub async fn reconfigure(&self, candidate: Candidate) -> Result<Reconfigured, MailBuildError> {
        let _guard = self.core.0.install.lock().await;
        let transport = transport_for(&candidate.config);
        self.core
            .0
            .install_locked(candidate.generation, candidate.config, transport)
    }

    /// [`Self::reconfigure`] with a caller-built transport, as [`Self::new`] takes one.
    ///
    /// # Errors
    /// A field-only error for an invalid sender or a missing transport; the old state stays.
    pub async fn reconfigure_with_transport(
        &self,
        candidate: Candidate,
        transport: Option<Arc<dyn Transport>>,
    ) -> Result<Reconfigured, MailBuildError> {
        let _guard = self.core.0.install.lock().await;
        self.core
            .0
            .install_locked(candidate.generation, candidate.config, Ok(transport))
    }

    /// Inject where this process learns later configuration (see [`Self::refresh_if_stale`]).
    pub fn set_source(&self, source: Arc<dyn ConfigSource>) {
        *self
            .core
            .0
            .source
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(source);
        *self
            .core
            .0
            .last_fetch
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    /// Ask the source for a newer configuration, at most once per five seconds.
    pub async fn refresh_if_stale(&self) {
        self.core.0.refresh_if_stale().await;
    }

    /// The maximum network time of one attempt in the current state.
    #[must_use]
    pub fn attempt_budget(&self) -> Duration {
        self.snapshot().config().attempt_budget()
    }

    async fn store(
        &self,
        cx: &Ctx,
        message: &EmailMessage,
        delivery: Delivery,
    ) -> Result<EmailReceipt, EmailError> {
        authorize(cx)?;
        self.core.0.refresh_if_stale().await;
        if !self.is_enabled() {
            return Err(EmailError::Disabled);
        }
        message.validate()?;
        message
            .to
            .address()
            .parse::<lettre::Address>()
            .map_err(|_| EmailError::Invalid {
                field: "to",
                rule: "address_syntax",
            })?;
        let system = system_ctx(self.core.0.clock.clone(), cx);
        let mut tx = Tx::begin(&self.core.0.db, SCHEMA, &system)
            .await
            .map_err(repo::database)?;
        let receipt = repo::store(&mut tx, cx, message, delivery, self.core.0.clock.now()).await?;
        if delivery == Delivery::Queued && receipt.created {
            let jobs = self
                .jobs
                .get()
                .and_then(WeakJobs::upgrade)
                .ok_or(EmailError::Unavailable("jobs"))?;
            jobs.enqueue(
                &mut tx,
                JobDraft::new("mail.send", &json!({"message_id": receipt.id}))
                    .unique_key(&format!("mail.send:{}", receipt.id)),
            )
            .await
            .map_err(|error| match error {
                wrapt_jobs::JobsError::Db(_) => EmailError::Unavailable("database"),
                _ => EmailError::Unavailable("jobs"),
            })?;
        }
        tx.commit().await.map_err(repo::database)?;
        Ok(receipt)
    }
}

/// A [`Mail`] held weakly (see [`Mail::downgrade`]).
#[derive(Clone)]
pub struct WeakMailHandle(WeakMail);

impl WeakMailHandle {
    /// The service, unless every strong handle is gone.
    #[must_use]
    pub fn upgrade(&self) -> Option<Mail> {
        self.0.upgrade().ok()
    }
}

/// A [`Mail`] held weakly (see [`Mail::weak_sender`]).
#[derive(Clone)]
struct WeakMail {
    core: std::sync::Weak<Core>,
    jobs: Arc<OnceLock<WeakJobs>>,
}

impl WeakMail {
    fn upgrade(&self) -> Result<Mail, EmailError> {
        let core = self.core.upgrade().ok_or(EmailError::Unavailable("mail"))?;
        Ok(Mail {
            core: MailCore(core),
            jobs: self.jobs.clone(),
        })
    }
}

#[async_trait::async_trait]
impl EmailSender for WeakMail {
    async fn send(&self, cx: &Ctx, message: EmailMessage) -> Result<Delivered, EmailError> {
        self.upgrade()?.send(cx, message).await
    }

    async fn enqueue(&self, cx: &Ctx, message: EmailMessage) -> Result<EmailReceipt, EmailError> {
        self.upgrade()?.enqueue(cx, message).await
    }

    async fn get(&self, cx: &Ctx, id: EmailId) -> Result<EmailView, EmailError> {
        self.upgrade()?.get(cx, id).await
    }

    fn attempt_budget(&self) -> Duration {
        self.core.upgrade().map_or_else(
            || MailConfig::default().attempt_budget(),
            |core| core.snapshot().config().attempt_budget(),
        )
    }
}

#[async_trait::async_trait]
impl EmailSender for Mail {
    async fn send(&self, cx: &Ctx, message: EmailMessage) -> Result<Delivered, EmailError> {
        let receipt = self.store(cx, &message, Delivery::Direct).await?;
        match attempt::run(
            &self.core,
            cx,
            receipt.id,
            SendTiming::from_config(self.snapshot().config()),
        )
        .await?
        {
            AttemptOutcome::Sent {
                provider_message_id,
            } => Ok(Delivered {
                id: receipt.id,
                provider_message_id,
                created: receipt.created,
            }),
            AttemptOutcome::AlreadySent {
                provider_message_id,
            } => Ok(Delivered {
                id: receipt.id,
                provider_message_id,
                created: false,
            }),
            AttemptOutcome::InFlight { retry_after } => Err(EmailError::InFlight { retry_after }),
            AttemptOutcome::Transient { code, .. } => Err(EmailError::Transient { code }),
            AttemptOutcome::Failed { code, .. } => Err(EmailError::Rejected { code }),
            AttemptOutcome::Missing => Err(EmailError::NotFound),
        }
    }

    async fn enqueue(&self, cx: &Ctx, message: EmailMessage) -> Result<EmailReceipt, EmailError> {
        self.store(cx, &message, Delivery::Queued).await
    }

    async fn get(&self, cx: &Ctx, id: EmailId) -> Result<EmailView, EmailError> {
        authorize(cx)?;
        let system = system_ctx(self.core.0.clock.clone(), cx);
        let mut tx = Tx::begin(&self.core.0.db, SCHEMA, &system)
            .await
            .map_err(repo::database)?;
        let view = repo::get(&mut tx, id)
            .await?
            .ok_or(EmailError::NotFound)?
            .into_view()?;
        tx.commit().await.map_err(repo::database)?;
        Ok(view)
    }

    fn attempt_budget(&self) -> Duration {
        Self::attempt_budget(self)
    }
}

pub(crate) fn authorize(cx: &Ctx) -> Result<(), EmailError> {
    if cx.actor().kind() == ActorKind::Agent {
        Err(EmailError::Forbidden)
    } else {
        Ok(())
    }
}

pub(crate) fn system_ctx(clock: Arc<dyn Clock>, cx: &Ctx) -> Ctx {
    Ctx::builder(
        Actor::System {
            user_id: SYSTEM_USER_ID,
            component: "mail".to_owned(),
        },
        Arc::new(Principal::system()),
        clock,
    )
    .correlation_id(cx.correlation_id())
    .build()
    .unwrap_or_else(|_| unreachable!("the system actor and principal share the system user"))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use serde_json::json;

    use super::*;

    fn config(value: serde_json::Value) -> MailConfig {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn the_configured_transport_is_built_and_disabled_mail_has_none() {
        assert!(transport_for(&MailConfig::default()).unwrap().is_none());
        let ses = config(json!({
            "transport": "ses", "from": "Wrapt <wrapt@wrapt.example>",
            "ses": {"role_arn": "arn:aws:iam::000000000000:role/fictional-sender"}
        }));
        assert!(transport_for(&ses).unwrap().is_some());
        let smtp = config(json!({
            "transport": "smtp", "from": "wrapt@wrapt.example",
            "smtp": {"host": "127.0.0.1", "tls": "none"}
        }));
        assert!(transport_for(&smtp).unwrap().is_some());
    }

    #[test]
    fn a_transport_without_its_section_or_sender_is_refused() {
        let no_section = config(json!({"transport": "ses", "from": "wrapt@wrapt.example"}));
        assert_eq!(
            transport_for(&no_section).err(),
            Some(MailBuildError { field: "ses" })
        );
        let no_from = config(json!({"transport": "ses", "ses": {}}));
        assert_eq!(
            transport_for(&no_from).err(),
            Some(MailBuildError { field: "from" })
        );
        let smtp_only = config(json!({
            "transport": "ses", "from": "wrapt@wrapt.example",
            "smtp": {"host": "127.0.0.1"}
        }));
        assert_eq!(
            transport_for(&smtp_only).err(),
            Some(MailBuildError { field: "ses" })
        );
    }
}
