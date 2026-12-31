//! Contract of the platform `integrations` service (ADR-0015, SV3): connections to external
//! providers, their credentials, webhooks and sync.
//!
//! This crate is the public face of the service. Modules (Threads now, Tasks and Loops later)
//! depend on it and hold an `Arc<dyn ...>` of one of its traits; the SPA's client generator reads
//! its DTOs; the connectors (`wrapt-integrations-github`, `wrapt-integrations-google`)
//! implement its [`sdk`] traits. It depends only on `wrapt-core` and pure crates (ADR-0002),
//! never on the database, the HTTP stack or an HTTP client.
//!
//! * [`dto`]: request and response bodies of the status API (snake_case on the wire);
//! * [`error`]: [`IntegrationsError`] with stable codes;
//! * [`events`]: names and payloads of the service's events;
//! * [`sdk`]: the connector SDK (D2) and the [`Host`](sdk::Host) the core offers connectors;
//! * [`domain`]: [`GithubRepoAccess`], [`GithubApi`], [`RunnerSecrets`], [`CloudServers`], the provider-keyed
//!   [`PersonalCredentials`], [`GoogleCalendar`] and [`GranolaNotes`] for modules (D3);
//! * [`ads`]: the ad-report items and the request port between Campaigns and the ad connectors;
//! * [`granola`]: the Granola note types [`GranolaNotes`] returns;
//! * [`meet`]: the Drive file types and the byte stream [`GoogleMeetRecordings`] returns;
//! * [`stripe`]: the DTOs and null objects of [`StripeApi`] and [`StripeEvents`] (DT7c);
//! * [`zoom`]: the recording types [`ZoomRecordings`] returns.
#![warn(missing_docs)]

pub mod ads;
pub mod domain;
pub mod dto;
pub mod error;
pub mod events;
pub mod granola;
pub mod mail;
pub mod meet;
pub mod sdk;
pub mod stripe;
pub mod zoom;

use async_trait::async_trait;
use wrapt_core::Ctx;

pub use domain::{
    ActionReceipts, CLOUD_IMAGE, CallCtx, CloudChoices, CloudConnection, CloudError,
    CloudProviderInfo, CloudRegion, CloudServerRef, CloudServerStatus, CloudServers, CloudSize,
    CreateServer, GithubApi, GithubRepoAccess, GoogleCalendar, GoogleMail, GoogleMeetRecordings,
    GranolaNotes, MAIL_SECRET_MAX_BYTES, MailSecretValue, MailSecrets, NoCloudServers,
    NoPersonalCredentials, PersonalCredential, PersonalCredentials, RUNNER_SECRET_MAX_BYTES,
    RepoListOutcome, RepoListQuery, RepoSummary, RepoTokenOutcome, RepoTokenRequest, RevokeReason,
    RevokeThreadTokens, RunnerSecretValue, RunnerSecrets, StripeApi, StripeEvents, ThreadTokens,
    ZoomRecordings, valid_mail_secret_reference, valid_runner_profile_name,
    valid_runner_secret_name,
};
pub use dto::{
    AuthMode, CatalogEntry, ConnectRequest, Connection, ConnectionEmail, ConnectionId, Descriptor,
    EmailState, GMAIL_SEND_SCOPE, OAuthStart, OriginBinding, OriginBindingKind, PersonRef,
    ReconnectRequest, ScopeKind, SecretValue, Status, StreamStatus,
};
pub use error::IntegrationsError;
pub use granola::{GranolaNote, GranolaNoteRead};
pub use mail::{
    ActionReceiptRecord, MailContext, MailInvalid, MailSendError, OutboundEmail, receipt_key,
};
pub use meet::{ByteStream, DriveFileMeta, DriveFileRead};
pub use stripe::{
    EventVia, NoStripeApi, NoStripeEvents, RateProfile, StripeApiError, StripeEventEnvelope,
    StripeListParams, StripeObjectKind, StripePage, StripeRaw,
};
pub use zoom::{ZoomRecordingFile, ZoomRecordingMeta, ZoomRecordingRead};

/// The module name: the first segment of the service's event types and the schema name.
pub const MODULE: &str = "integrations";

/// The integrations service: the status API's operations (D13). Every method authorizes the
/// caller itself; no method returns a credential.
#[wrapt_core::contract]
#[async_trait]
pub trait IntegrationsService: Send + Sync {
    /// The providers this server knows, each with whether it is configured.
    ///
    /// # Errors
    /// [`IntegrationsError::Forbidden`] for guests and agents.
    async fn catalog(&self, cx: &Ctx) -> Result<Vec<CatalogEntry>, IntegrationsError>;

    /// Connections the caller may see: all for admins, their own user connections for members.
    ///
    /// # Errors
    /// [`IntegrationsError::Forbidden`] for guests and agents.
    async fn list_connections(&self, cx: &Ctx) -> Result<Vec<Connection>, IntegrationsError>;

    /// Connects (or, for the same account, reconnects) a provider account.
    ///
    /// # Errors
    /// [`IntegrationsError::UnknownProvider`], [`InvalidConfig`](IntegrationsError::InvalidConfig),
    /// [`MissingSecret`](IntegrationsError::MissingSecret),
    /// [`UnsupportedScope`](IntegrationsError::UnsupportedScope),
    /// [`ProviderRejected`](IntegrationsError::ProviderRejected),
    /// [`ProviderUnavailable`](IntegrationsError::ProviderUnavailable),
    /// [`KeyMissing`](IntegrationsError::KeyMissing), [`Forbidden`](IntegrationsError::Forbidden).
    async fn connect(
        &self,
        cx: &Ctx,
        #[in_process = "keys stay in the server"] req: ConnectRequest,
    ) -> Result<Connection, IntegrationsError>;

    /// Replaces the credentials of an existing connection (a new secret version) and makes it
    /// active again once the provider accepts them.
    ///
    /// # Errors
    /// As [`connect`](Self::connect), and [`NotFound`](IntegrationsError::NotFound).
    async fn reconnect(
        &self,
        cx: &Ctx,
        id: ConnectionId,
        #[in_process = "keys stay in the server"] req: ReconnectRequest,
    ) -> Result<Connection, IntegrationsError>;

    /// Disconnects: status `revoked`, credentials deactivated, sync paused.
    ///
    /// # Errors
    /// [`NotFound`](IntegrationsError::NotFound) for a missing or invisible connection,
    /// [`Forbidden`](IntegrationsError::Forbidden).
    async fn disconnect(&self, cx: &Ctx, id: ConnectionId)
    -> Result<Connection, IntegrationsError>;

    /// The registrations at providers that hold this instance's address: each OAuth connector's
    /// redirect, each connection's webhook and Google Calendar push. Admin only; the result
    /// carries webhook endpoint tokens, so it is never logged. The default answers nothing, for
    /// test stand-ins that do not model it.
    ///
    /// # Errors
    /// [`IntegrationsError::Forbidden`] for anyone but an admin.
    async fn origin_bindings(&self, cx: &Ctx) -> Result<Vec<OriginBinding>, IntegrationsError> {
        let _ = cx;
        Ok(Vec::new())
    }
}
