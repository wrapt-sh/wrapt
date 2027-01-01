//! Domain traits modules use (D3). The core hands out an `Arc<dyn ...>` of each; the connector
//! crates implement them with a [`ConnCtx`](crate::sdk::ConnCtx) from the [`Host`](crate::sdk::Host).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use async_trait::async_trait;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::time::Timestamp;

use crate::dto::{ConnectionId, ScopeKind, Status};
use crate::error::IntegrationsError;
use crate::events::{GithubCheckSuiteSyncedV1, GithubPullRequestSyncedV1, GoogleCalendarEvent};
use crate::granola::GranolaNoteRead;
use crate::mail::{ActionReceiptRecord, MailSendError, OutboundEmail};
use crate::meet::{ByteStream, DriveFileRead};
use crate::sdk::{ActionReceipt, ConnectionInfo, RevocationSummary};
use crate::stripe::{
    EventVia, RateProfile, StripeApiError, StripeEventEnvelope, StripeListParams, StripeObjectKind,
    StripePage, StripeRaw,
};
use crate::zoom::ZoomRecordingRead;

/// Per-thread GitHub tokens (ADR-0055).
#[wrapt_core::contract]
#[async_trait]
pub trait GithubRepoAccess: Send + Sync {
    /// Mints a token for the repositories of a thread. Callers: system or service-account
    /// contexts only (anyone else gets [`IntegrationsError::Forbidden`]).
    ///
    /// # Errors
    /// [`IntegrationsError::Forbidden`], [`ProviderUnavailable`](IntegrationsError::ProviderUnavailable),
    /// [`Internal`](IntegrationsError::Internal).
    #[in_process = "keys stay in the server"]
    async fn thread_token(
        &self,
        cx: &Ctx,
        req: &RepoTokenRequest,
    ) -> Result<RepoTokenOutcome, IntegrationsError>;

    /// The repositories the GitHub installations cover, one page (OV4h). Reads the connection's
    /// cached list (names, visibility, default branch) and returns no credential. With `refresh` the
    /// connection re-reads GitHub, which may renew its own read-only installation token; it never
    /// mints a thread token. The caller's authorisation is the caller's.
    ///
    /// # Errors
    /// [`ProviderUnavailable`](IntegrationsError::ProviderUnavailable) is not returned for a
    /// refresh that failed (the cache is listed with `refreshed: false`);
    /// [`Internal`](IntegrationsError::Internal).
    async fn installation_repositories(
        &self,
        _cx: &Ctx,
        _query: &RepoListQuery,
    ) -> Result<RepoListOutcome, IntegrationsError> {
        Ok(RepoListOutcome::NotConfigured)
    }

    /// Which of `repos` (`owner/name`, any case) the installations cover, from the cached list;
    /// the answer spells each as it was requested. Empty with no connection.
    ///
    /// # Errors
    /// [`Internal`](IntegrationsError::Internal).
    async fn covers(
        &self,
        _cx: &Ctx,
        _repos: &[String],
    ) -> Result<BTreeSet<String>, IntegrationsError> {
        Ok(BTreeSet::new())
    }

    /// One summary per holder (thread key) over its unexpired issued tokens. The default
    /// tracks nothing and answers an empty list.
    ///
    /// # Errors
    /// [`IntegrationsError::Forbidden`], [`Internal`](IntegrationsError::Internal).
    async fn thread_tokens(&self, _cx: &Ctx) -> Result<Vec<ThreadTokens>, IntegrationsError> {
        Ok(Vec::new())
    }

    /// Revokes the live tokens issued to one holder (a thread key) and attempts the revocation
    /// at the provider. The default revokes nothing and answers a zero summary.
    ///
    /// # Errors
    /// [`IntegrationsError::Forbidden`], [`Internal`](IntegrationsError::Internal).
    async fn revoke_thread_tokens(
        &self,
        _cx: &Ctx,
        _req: &RevokeThreadTokens,
    ) -> Result<RevocationSummary, IntegrationsError> {
        Ok(RevocationSummary::default())
    }
}

/// Why issued tokens are revoked (ADR-0057 control 6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevokeReason {
    /// The thread's grant gained a restricted data class after the token was minted.
    ClassGained,
    /// The thread ended.
    ThreadEnded,
    /// A repository the token covers turned public.
    RepositoryPublic,
}

impl RevokeReason {
    /// The stable wire and storage string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ClassGained => "class_gained",
            Self::ThreadEnded => "thread_ended",
            Self::RepositoryPublic => "repository_public",
        }
    }

    /// The reason for a wire string, or `None` when it is unknown.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "class_gained" => Some(Self::ClassGained),
            "thread_ended" => Some(Self::ThreadEnded),
            "repository_public" => Some(Self::RepositoryPublic),
            _ => None,
        }
    }
}

/// The issued tokens of one holder (a thread key), over its unexpired tokens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadTokens {
    /// The holder: the thread key the tokens were issued for (`TH-12`).
    pub purpose: String,
    /// Tokens in state `live`.
    pub live: usize,
    /// Live tokens minted without the public-write block.
    pub live_unrestricted: usize,
    /// Tokens in state `revoking`.
    pub revoking: usize,
    /// The latest revocation request or completion time of the holder's tokens.
    pub last_change_at: Option<Timestamp>,
}

/// A request to revoke the live tokens of one holder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevokeThreadTokens {
    /// The holder (thread key).
    pub purpose: String,
    /// Revoke only the tokens minted without the public-write block.
    pub only_unrestricted: bool,
    /// Why.
    pub reason: RevokeReason,
}

/// One page of the installations' repositories asked for (OV4h).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoListQuery {
    /// A case-insensitive substring of the full name.
    pub q: Option<String>,
    /// The lower-cased full name the page starts after (the previous page's `next`).
    pub after: Option<String>,
    /// The page size, clamped to 1..=200.
    pub limit: u16,
    /// Re-read the installations first (a first page without a search): best effort, under a
    /// short deadline.
    pub refresh: bool,
}

/// A repository an installation covers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoSummary {
    /// `owner/name` as GitHub spells it.
    pub full_name: String,
    /// Whether it is private.
    pub private: bool,
    /// The default branch.
    pub default_branch: String,
    /// The connection that lists it (the oldest when several installations do).
    pub connection_id: ConnectionId,
}

/// The answer of [`GithubRepoAccess::installation_repositories`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepoListOutcome {
    /// There is no GitHub App or no active GitHub connection.
    NotConfigured,
    /// A page, sorted by lower-cased full name.
    Listed {
        /// The page.
        items: Vec<RepoSummary>,
        /// The `after` of the next page; `None` after the last.
        next: Option<String>,
        /// Whether the installations were re-read for this answer.
        refreshed: bool,
    },
}

/// The most bytes a runner secret may hold.
pub const RUNNER_SECRET_MAX_BYTES: usize = 64 * 1024;

/// Whether `profile` is a runner profile name: 1 to 64 lowercase letters, digits and dashes.
#[must_use]
pub fn valid_runner_profile_name(profile: &str) -> bool {
    (1..=64).contains(&profile.len())
        && profile
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Whether `name` is a runner secret name (the `NAME` of `store:NAME`): a lowercase slug of 1 to
/// 64 characters from `[a-z0-9_-]`, starting with a letter or a digit.
#[must_use]
pub fn valid_runner_secret_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// A runner secret's value, as `open` hands it out. Redacted `Debug`, no `Serialize`.
#[derive(Clone)]
pub struct RunnerSecretValue(SecretString);

impl RunnerSecretValue {
    /// Wraps a secret.
    #[must_use]
    pub const fn new(secret: SecretString) -> Self {
        Self(secret)
    }

    /// The value. Call sites should be few and deliberate.
    #[must_use]
    pub fn expose(&self) -> &str {
        self.0.expose_secret()
    }

    /// The inner secret.
    #[must_use]
    pub fn into_secret(self) -> SecretString {
        self.0
    }
}

impl fmt::Debug for RunnerSecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RunnerSecretValue([redacted])")
    }
}

impl PartialEq for RunnerSecretValue {
    /// Compares the values (not constant-time; for tests only).
    fn eq(&self, other: &Self) -> bool {
        self.expose() == other.expose()
    }
}

impl Eq for RunnerSecretValue {}

/// Secrets that runner profiles name with `store:NAME` (OS4b-4, ADR-0117). Values go in through
/// [`set`](Self::set) and come out only through [`open`](Self::open), for the service that
/// delivers them to a controller.
#[wrapt_core::contract(in_process = "keys stay in the server")]
#[async_trait]
pub trait RunnerSecrets: Send + Sync {
    /// Stores or rotates `profile`/`name`. Human administrator contexts only; the caller (Threads)
    /// checks the step-up and that the profile exists.
    ///
    /// # Errors
    /// [`IntegrationsError::Forbidden`], [`InvalidConfig`](IntegrationsError::InvalidConfig) for a
    /// bad profile, name or value, [`KeyMissing`](IntegrationsError::KeyMissing).
    async fn set(
        &self,
        cx: &Ctx,
        profile: &str,
        name: &str,
        value: SecretString,
    ) -> Result<(), IntegrationsError>;

    /// Removes `profile`/`name`; whether it existed. Human administrator contexts only.
    ///
    /// # Errors
    /// [`IntegrationsError::Forbidden`], [`InvalidConfig`](IntegrationsError::InvalidConfig).
    async fn delete(&self, cx: &Ctx, profile: &str, name: &str) -> Result<bool, IntegrationsError>;

    /// The names set for `profile`, sorted; never a value. Human administrator contexts only.
    ///
    /// # Errors
    /// [`IntegrationsError::Forbidden`], [`InvalidConfig`](IntegrationsError::InvalidConfig).
    async fn names(&self, cx: &Ctx, profile: &str) -> Result<Vec<String>, IntegrationsError>;

    /// The value of `profile`/`name`, or `None`. Callers: system or service-account contexts only
    /// (anyone else gets [`IntegrationsError::Forbidden`]). Every call is audited.
    ///
    /// # Errors
    /// [`IntegrationsError::Forbidden`], [`InvalidConfig`](IntegrationsError::InvalidConfig),
    /// [`KeyMissing`](IntegrationsError::KeyMissing).
    async fn open(
        &self,
        cx: &Ctx,
        profile: &str,
        name: &str,
    ) -> Result<Option<RunnerSecretValue>, IntegrationsError>;
}

/// What a thread needs a GitHub token for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoTokenRequest {
    /// The repositories as `owner/name`.
    pub repositories: Vec<String>,
    /// What the token is for, for the audit row: a thread key such as `TH-12`.
    pub purpose: String,
    /// The thread's grant carries a restricted data class (ADR-0057 control 6): the token must
    /// not cover any public repository. Visibility is read fresh from GitHub at mint time.
    pub block_public_writes: bool,
}

/// The answer of [`GithubRepoAccess::thread_token`].
#[derive(Clone)]
pub enum RepoTokenOutcome {
    /// There is no GitHub App or no active GitHub connection.
    NotConfigured,
    /// A token for the repositories GitHub granted.
    Issued {
        /// The installation token. Secret.
        token: SecretString,
        /// When it stops working (one hour).
        expires_at: Timestamp,
        /// The repositories it covers.
        repositories: Vec<String>,
        /// The requested repositories no installation covers.
        denied: Vec<String>,
        /// The requested repositories left out of the token because they are public and the
        /// request blocked public writes. Empty when it did not.
        public_read_only: Vec<String>,
    },
    /// The request blocked public writes and every covered repository is public: no token.
    NoWriteToken {
        /// The requested repositories left out because they are public.
        public_read_only: Vec<String>,
        /// The requested repositories no installation covers.
        denied: Vec<String>,
    },
    /// None of the repositories is covered.
    Denied {
        /// The requested repositories.
        denied: Vec<String>,
    },
    /// A revocation of one of this holder's tokens is pending; no token was minted.
    RevocationPending,
}

impl fmt::Debug for RepoTokenOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotConfigured => f.write_str("NotConfigured"),
            Self::RevocationPending => f.write_str("RevocationPending"),
            Self::Issued {
                expires_at,
                repositories,
                denied,
                public_read_only,
                ..
            } => f
                .debug_struct("Issued")
                .field("token", &"[redacted]")
                .field("expires_at", expires_at)
                .field("repositories", repositories)
                .field("denied", denied)
                .field("public_read_only", public_read_only)
                .finish(),
            Self::NoWriteToken {
                public_read_only,
                denied,
            } => f
                .debug_struct("NoWriteToken")
                .field("public_read_only", public_read_only)
                .field("denied", denied)
                .finish(),
            Self::Denied { denied } => f.debug_struct("Denied").field("denied", denied).finish(),
        }
    }
}

impl PartialEq for RepoTokenOutcome {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::NotConfigured, Self::NotConfigured)
            | (Self::RevocationPending, Self::RevocationPending) => true,
            (
                Self::Issued {
                    token: a,
                    expires_at: ea,
                    repositories: ra,
                    denied: da,
                    public_read_only: pa,
                },
                Self::Issued {
                    token: b,
                    expires_at: eb,
                    repositories: rb,
                    denied: db,
                    public_read_only: pb,
                },
            ) => {
                a.expose_secret() == b.expose_secret()
                    && ea == eb
                    && ra == rb
                    && da == db
                    && pa == pb
            }
            (
                Self::NoWriteToken {
                    public_read_only: pa,
                    denied: da,
                },
                Self::NoWriteToken {
                    public_read_only: pb,
                    denied: db,
                },
            ) => pa == pb && da == db,
            (Self::Denied { denied: a }, Self::Denied { denied: b }) => a == b,
            _ => false,
        }
    }
}

/// Reads of GitHub for other modules (WK3: manual pull request links, ADR-0035).
#[wrapt_core::contract(remote = "github")]
#[async_trait]
pub trait GithubApi: Send + Sync {
    /// The provider's state of one pull request, or `None` when it does not exist or no
    /// connection covers the repository.
    ///
    /// # Errors
    /// [`IntegrationsError::ProviderUnavailable`], [`Internal`](IntegrationsError::Internal).
    async fn pull_request(
        &self,
        cx: &Ctx,
        repository: &str,
        number: u64,
    ) -> Result<Option<GithubPullRequestSyncedV1>, IntegrationsError>;

    /// Who connected which GitHub login (OB3, ADR-0035 D6). The keys are the lower-cased logins
    /// among `logins` that exactly one person connected through the `github_user` provider;
    /// the value is that person's user id. Only active user-scope connections count; a login
    /// connected by two different people is withheld, and logins not asked for are never
    /// returned.
    ///
    /// # Errors
    /// [`IntegrationsError::Internal`] when the connections cannot be read.
    async fn users_by_login(
        &self,
        cx: &Ctx,
        logins: &[String],
    ) -> Result<BTreeMap<String, Uuid>, IntegrationsError>;

    /// The GitHub logins the given people connected through the `github_user` provider (the
    /// reverse of [`users_by_login`](Self::users_by_login); OB3, ADR-0035, C15). Only active
    /// user-scope connections owned by one of `users` count. The logins are as GitHub spells
    /// them, sorted and without duplicates. Unlike `users_by_login`, a login shared by two
    /// people is returned for each of them: the privacy functions must find everything a
    /// subject connected. A person with no connection yields nothing.
    ///
    /// # Errors
    /// [`IntegrationsError::Internal`] when the connections cannot be read.
    async fn logins_of(&self, cx: &Ctx, users: &[Uuid]) -> Result<Vec<String>, IntegrationsError>;

    /// Every check suite on commit `head_sha` of `repository` (`owner/name`) as the provider has
    /// it now, with the fields of `integrations.github_check_suite.synced` and `origin: fetch`
    /// (threads-composer TC9b: Threads reads the suites of a newly linked head, so suites that
    /// ran before the link count). An empty list when the commit has no suites; `None` when no
    /// connection covers the repository, GitHub has no such commit, or `head_sha` is not a
    /// commit SHA.
    ///
    /// The default answers `None`, as a server without GitHub does.
    ///
    /// # Errors
    /// [`IntegrationsError::ProviderUnavailable`], [`Internal`](IntegrationsError::Internal).
    async fn check_suites(
        &self,
        cx: &Ctx,
        repository: &str,
        head_sha: &str,
    ) -> Result<Option<Vec<GithubCheckSuiteSyncedV1>>, IntegrationsError> {
        let _ = (cx, repository, head_sha);
        Ok(None)
    }
}

/// A person's own credential for a provider and the base URL of the connection it came from.
#[derive(Clone)]
pub struct PersonalCredential {
    /// The API key. Secret: never logged or printed.
    pub token: SecretString,
    /// The provider API base URL of the connection the key came from.
    pub base_url: String,
}

impl fmt::Debug for PersonalCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PersonalCredential")
            .field("token", &"[redacted]")
            .field("base_url", &self.base_url)
            .finish()
    }
}

/// Each person's own credential per provider (ADR-0121 P5):
/// threads deliver the credential of the thread's owner and no one else's. A failed lookup is an
/// error, never `None`: callers tell "absent" from "could not ask".
#[wrapt_core::contract(in_process = "keys stay in the server")]
#[async_trait]
pub trait PersonalCredentials: Send + Sync {
    /// The credential of `user`'s own active user-scope connection to `provider`. A person with
    /// several such connections gets the newest. `None` when the person has no active
    /// connection, or when nothing serves `provider` here. An organization connection, or
    /// another person's, is never returned.
    ///
    /// # Errors
    /// [`IntegrationsError::ProviderUnavailable`] when the provider is served but not wired,
    /// [`Internal`](IntegrationsError::Internal).
    async fn credential_of(
        &self,
        cx: &Ctx,
        provider: &str,
        user: Uuid,
    ) -> Result<Option<PersonalCredential>, IntegrationsError>;
}

/// The [`PersonalCredentials`] of a server where no provider is served: nobody has a credential.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoPersonalCredentials;

#[async_trait]
impl PersonalCredentials for NoPersonalCredentials {
    async fn credential_of(
        &self,
        _cx: &Ctx,
        _provider: &str,
        _user: Uuid,
    ) -> Result<Option<PersonalCredential>, IntegrationsError> {
        Ok(None)
    }
}

/// Reads of Google Calendar for other modules (ADR-0046: Meetings expands a series through the
/// connector's client).
#[wrapt_core::contract]
#[async_trait]
pub trait GoogleCalendar: Send + Sync {
    /// The instances of the recurring event `event_id` between `time_min` and `time_max`,
    /// cancelled ones included (`showDeleted`), all pages up to a limit. Callers: system or
    /// service-account contexts only. Events are minimised the way the stream minimises them.
    ///
    /// # Errors
    /// [`IntegrationsError::Forbidden`] for other callers; [`NotFound`](IntegrationsError::NotFound)
    /// for a missing connection or event; [`ProviderUnavailable`](IntegrationsError::ProviderUnavailable)
    /// for transient failures, rate limits and a missing client;
    /// [`ProviderRejected`](IntegrationsError::ProviderRejected) when the grant is gone.
    async fn instances(
        &self,
        cx: &Ctx,
        connection_id: ConnectionId,
        event_id: &str,
        time_min: Timestamp,
        time_max: Timestamp,
    ) -> Result<Vec<GoogleCalendarEvent>, IntegrationsError>;
}

/// Sending mail through a person's own Gmail (ML1a, ADR-0110 §3).
///
/// The Google connector implements it as the raw send; the composition root hands modules the
/// persisting boundary around it, which writes the receipt and the `integrations.action.*` event
/// in one transaction and answers a repeated key with the stored receipt and no second call.
#[wrapt_core::contract]
#[async_trait]
pub trait GoogleMail: Send + Sync {
    /// Sends `email` from the Google connection of `user_id`, `From:` that connection's address.
    ///
    /// Only a person's own session may call it (`PrincipalKind::Session`, actor not an agent, and
    /// `user_id` is the caller): a token, agent, service account or system context gets
    /// [`MailSendError::Forbidden`]. `idempotency_key` is server-derived by the caller; it also
    /// becomes the message's `Message-ID`. The returned receipt's `external_id` is the Gmail
    /// message id and `detail.thread_id` the thread id.
    ///
    /// # Errors
    /// [`MailSendError`]: validation, `NotEnabled`, `NeedsReauth`, `Rejected`, `RateLimited`,
    /// `Transient`, `OutcomeUnknown`, `IdempotencyKeyReused`, `Forbidden`, `Internal`.
    async fn send(
        &self,
        cx: &Ctx,
        user_id: Uuid,
        email: OutboundEmail,
        idempotency_key: &str,
    ) -> Result<ActionReceipt, MailSendError>;
}

/// Read-only lookup of stored action receipts (review answer M2): a sweeper or `settle` recovers
/// a send whose receipt committed before the caller recorded it.
#[wrapt_core::contract]
#[async_trait]
pub trait ActionReceipts: Send + Sync {
    /// The receipt stored under `idempotency_key` (the stored form, see
    /// [`receipt_key`](crate::mail::receipt_key)), or `None`. Callers: system and service-account
    /// contexts only.
    ///
    /// # Errors
    /// [`IntegrationsError::Forbidden`] for other callers, [`Internal`](IntegrationsError::Internal).
    async fn action_receipt(
        &self,
        cx: &Ctx,
        idempotency_key: &str,
    ) -> Result<Option<ActionReceiptRecord>, IntegrationsError>;
}

/// Reads of Granola notes (ADR-0047 section 5): the Meetings module imports a note through it.
#[wrapt_core::contract]
#[async_trait]
pub trait GranolaNotes: Send + Sync {
    /// The full note: summary, transcript (every page), attendees, calendar event, folders.
    /// Callers: system or service-account contexts only (others get
    /// [`IntegrationsError::Forbidden`]). Uses the active `granola` connection;
    /// [`GranolaNoteRead::NotConfigured`] when there is none, and
    /// [`GranolaNoteRead::NotFound`] for a note that is deleted, unshared, not yet summarised or
    /// outside the connection's folder.
    ///
    /// # Errors
    /// [`IntegrationsError::Forbidden`], [`ProviderRejected`](IntegrationsError::ProviderRejected),
    /// [`ProviderUnavailable`](IntegrationsError::ProviderUnavailable),
    /// [`Internal`](IntegrationsError::Internal).
    async fn note(&self, cx: &Ctx, note_id: &str) -> Result<GranolaNoteRead, IntegrationsError>;
}

/// Reads of Meet recordings in a person's Drive (CC1b D6): Meetings checks a file and streams
/// its bytes through the connection that found it.
#[wrapt_core::contract]
#[async_trait]
pub trait GoogleMeetRecordings: Send + Sync {
    /// The metadata of the Drive file `file_id` read through connection `connection_id`: size,
    /// type, checksum, duration and whether it is in the trash. Never the file's name. Callers:
    /// system or service-account contexts only. A missing file, a refused read or an absent
    /// Google client are answers, not errors; none of them changes the connection's status.
    ///
    /// # Errors
    /// [`IntegrationsError::Forbidden`] for other callers; [`NotFound`](IntegrationsError::NotFound)
    /// for a missing connection; [`ProviderUnavailable`](IntegrationsError::ProviderUnavailable)
    /// for transient failures and rate limits;
    /// [`ProviderRejected`](IntegrationsError::ProviderRejected) when the grant is gone.
    async fn drive_file(
        &self,
        cx: &Ctx,
        connection_id: ConnectionId,
        file_id: &str,
    ) -> Result<DriveFileRead, IntegrationsError>;

    /// The bytes of the Drive file `file_id`, streamed: the body is never held in memory, a
    /// connection that idles for 60 s fails and there is no total timeout. A failure in the
    /// middle of the body is an `io::Error` item of the stream.
    ///
    /// # Errors
    /// As [`drive_file`](Self::drive_file); a missing or refused file is
    /// [`NotFound`](IntegrationsError::NotFound) or
    /// [`ProviderRejected`](IntegrationsError::ProviderRejected) with the code `forbidden`.
    #[in_process = "a stream of bytes"]
    async fn download(
        &self,
        cx: &Ctx,
        connection_id: ConnectionId,
        file_id: &str,
    ) -> Result<ByteStream, IntegrationsError>;
}

/// Reads of the Zoom account's cloud recordings (CC1b D7): Meetings checks a recording and
/// streams its files through the organisation's Zoom connection. Callers: system or
/// service-account contexts only. None of the errors changes the connection's status, except
/// that a refused token mint (the app's credentials are wrong) moves it to `needs_reauth`.
#[wrapt_core::contract]
#[async_trait]
pub trait ZoomRecordings: Send + Sync {
    /// The recording of the meeting instance `meeting_uuid` (`GET /meetings/{uuid}/recordings`;
    /// a UUID that starts with `/` or contains `//` is double URL-encoded). Never the topic.
    ///
    /// # Errors
    /// [`IntegrationsError::Forbidden`] for other callers;
    /// [`ProviderUnavailable`](IntegrationsError::ProviderUnavailable) for transient failures,
    /// rate limits and a missing connection;
    /// [`ProviderRejected`](IntegrationsError::ProviderRejected) when Zoom refuses the app.
    async fn recording(
        &self,
        cx: &Ctx,
        meeting_uuid: &str,
    ) -> Result<ZoomRecordingRead, IntegrationsError>;

    /// The bytes of one file of the recording, streamed: the file's fresh download URL is read
    /// first, the body is never held in memory, a connection that idles for 60 s fails and there
    /// is no total timeout. Redirects are followed only to `https` hosts and the access token is
    /// not sent to another host. A failure in the middle of the body is an `io::Error` item.
    ///
    /// # Errors
    /// As [`recording`](Self::recording); a missing recording or file is
    /// [`NotFound`](IntegrationsError::NotFound).
    #[in_process = "a stream of bytes"]
    async fn download(
        &self,
        cx: &Ctx,
        meeting_uuid: &str,
        file_id: &str,
    ) -> Result<ByteStream, IntegrationsError>;

    /// Whether the numeric meeting `meeting_id` belongs to this Zoom account (`GET
    /// /meetings/{id}`): `Some(true)` when Zoom serves it, `Some(false)` when it answers 404 or
    /// the error code 3001 (no such meeting here), `None` when it cannot tell.
    ///
    /// # Errors
    /// [`IntegrationsError::Forbidden`] for other callers.
    async fn meeting_in_account(
        &self,
        cx: &Ctx,
        meeting_id: i64,
    ) -> Result<Option<bool>, IntegrationsError>;
}

/// Reads of Stripe for the Revenue module (plan DT7c D4): one connection's key, the pinned API
/// version, one rate limiter per connection. Callers: system or service-account contexts only
/// ([`StripeApiError::Forbidden`] for others). Errors carry no provider text.
#[wrapt_core::contract]
#[async_trait]
pub trait StripeApi: Send + Sync {
    /// One object (with `expand[]` names), or `None` when Stripe answers 404. The bytes are the
    /// body exactly as received.
    ///
    /// # Errors
    /// [`StripeApiError`].
    async fn retrieve(
        &self,
        cx: &Ctx,
        connection: ConnectionId,
        kind: StripeObjectKind,
        id: &str,
        expand: &[&str],
    ) -> Result<Option<StripeRaw>, StripeApiError>;

    /// One page of a list (the kind's default parameters apply), paced by `profile`.
    ///
    /// # Errors
    /// [`StripeApiError`].
    async fn list_page(
        &self,
        cx: &Ctx,
        connection: ConnectionId,
        kind: StripeObjectKind,
        params: StripeListParams,
        profile: RateProfile,
    ) -> Result<StripePage, StripeApiError>;

    /// One page of the lines of invoice `invoice_id` (`/v1/invoices/{id}/lines`), after
    /// `starting_after`.
    ///
    /// # Errors
    /// [`StripeApiError`].
    async fn invoice_lines_page(
        &self,
        cx: &Ctx,
        connection: ConnectionId,
        invoice_id: &str,
        starting_after: Option<&str>,
    ) -> Result<StripePage, StripeApiError>;

    /// One page of the items of subscription `subscription_id`.
    ///
    /// # Errors
    /// [`StripeApiError`].
    async fn subscription_items_page(
        &self,
        cx: &Ctx,
        connection: ConnectionId,
        subscription_id: &str,
        starting_after: Option<&str>,
    ) -> Result<StripePage, StripeApiError>;

    /// One page of the refunds of charge `charge_id`.
    ///
    /// # Errors
    /// [`StripeApiError`].
    async fn refunds_for_charge_page(
        &self,
        cx: &Ctx,
        connection: ConnectionId,
        charge_id: &str,
        starting_after: Option<&str>,
    ) -> Result<StripePage, StripeApiError>;
}

/// Stripe events, implemented by the Revenue module and bound late into the Stripe connector
/// (plan DT7c D4). Both entry points run in jobs, never in a request.
#[wrapt_core::contract]
#[async_trait]
pub trait StripeEvents: Send + Sync {
    /// One event: from a verified webhook delivery or from the gap-fill read. A duplicate event
    /// is `Ok`.
    ///
    /// # Errors
    /// [`IntegrationsError`]; the connector maps it to a retry or a failure.
    async fn event(
        &self,
        cx: &Ctx,
        connection: &ConnectionInfo,
        event: StripeEventEnvelope,
        via: EventVia,
    ) -> Result<(), IntegrationsError>;

    /// The gap-fill cursor `since` is older than Stripe's 30-day event retention: events were
    /// lost and a partial backfill is needed.
    ///
    /// # Errors
    /// As [`event`](Self::event).
    async fn gap_exceeded(
        &self,
        cx: &Ctx,
        connection: &ConnectionInfo,
        since: Timestamp,
    ) -> Result<(), IntegrationsError>;
}

/// The most bytes a mail secret (the SMTP password) may hold.
pub const MAIL_SECRET_MAX_BYTES: usize = 4 * 1024;

/// Whether `reference` is a mail secret reference: a lowercase hex or uuid-like slug of 8 to 64
/// characters from `[a-f0-9-]`, starting and ending with a hex digit. It is an opaque id, never a
/// secret.
#[must_use]
pub fn valid_mail_secret_reference(reference: &str) -> bool {
    let b = reference.as_bytes();
    let hex = |c: u8| c.is_ascii_digit() || (b'a'..=b'f').contains(&c);
    (8..=64).contains(&b.len())
        && b.iter().all(|&c| hex(c) || c == b'-')
        && hex(b[0])
        && hex(b[b.len() - 1])
}

/// A mail secret's value, as `open` hands it out. Redacted `Debug`, no `Serialize`.
#[derive(Clone)]
pub struct MailSecretValue(SecretString);

impl MailSecretValue {
    /// Wraps a secret.
    #[must_use]
    pub const fn new(secret: SecretString) -> Self {
        Self(secret)
    }

    /// The value. Call sites should be few and deliberate.
    #[must_use]
    pub fn expose(&self) -> &str {
        self.0.expose_secret()
    }

    /// The inner secret.
    #[must_use]
    pub fn into_secret(self) -> SecretString {
        self.0
    }
}

impl fmt::Debug for MailSecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MailSecretValue([redacted])")
    }
}

impl PartialEq for MailSecretValue {
    /// Compares the values (not constant-time; for tests only).
    fn eq(&self, other: &Self) -> bool {
        self.expose() == other.expose()
    }
}

impl Eq for MailSecretValue {}

/// The SMTP password of the instance mail settings (OS6j, D2). Write-only: a value goes in
/// through [`set`](Self::set) under an immutable `reference` and comes out only through
/// [`open`](Self::open), for the service that builds the mail transport.
#[wrapt_core::contract(in_process = "keys stay in the server")]
#[async_trait]
pub trait MailSecrets: Send + Sync {
    /// Stores a value under a new `reference`. Human administrator contexts only. A reference is
    /// immutable: setting an existing one is refused. A change makes a new reference.
    ///
    /// # Errors
    /// [`IntegrationsError::Forbidden`], [`InvalidConfig`](IntegrationsError::InvalidConfig) for a
    /// bad reference or value or an existing reference, [`KeyMissing`](IntegrationsError::KeyMissing).
    async fn set(
        &self,
        cx: &Ctx,
        reference: &str,
        value: SecretString,
    ) -> Result<(), IntegrationsError>;

    /// Removes `reference`; whether it existed. Human administrator contexts only.
    ///
    /// # Errors
    /// [`IntegrationsError::Forbidden`], [`InvalidConfig`](IntegrationsError::InvalidConfig).
    async fn delete(&self, cx: &Ctx, reference: &str) -> Result<bool, IntegrationsError>;

    /// Whether a value is stored under `reference`; a flag only. Human administrator contexts only.
    ///
    /// # Errors
    /// [`IntegrationsError::Forbidden`], [`InvalidConfig`](IntegrationsError::InvalidConfig).
    async fn exists(&self, cx: &Ctx, reference: &str) -> Result<bool, IntegrationsError>;

    /// The value under `reference`, or `None`. System or service-account contexts only (anyone
    /// else gets [`IntegrationsError::Forbidden`]). Every call is audited.
    ///
    /// # Errors
    /// [`IntegrationsError::Forbidden`], [`InvalidConfig`](IntegrationsError::InvalidConfig),
    /// [`KeyMissing`](IntegrationsError::KeyMissing).
    async fn open(
        &self,
        cx: &Ctx,
        reference: &str,
    ) -> Result<Option<MailSecretValue>, IntegrationsError>;
}

#[cfg(test)]
mod runner_secret_tests {
    use super::*;

    #[test]
    fn profile_names() {
        assert!(valid_runner_profile_name("mac-mini-2"));
        for bad in ["", "Mac", "a_b", "a b", "a/b", &"a".repeat(65)] {
            assert!(!valid_runner_profile_name(bad), "{bad}");
        }
    }

    #[test]
    fn secret_names() {
        assert!(valid_runner_secret_name("repo_token"));
        assert!(valid_runner_secret_name("1key-x"));
        for bad in ["", "_a", "-a", "Key", "a.b", "a/b", "a b", &"a".repeat(65)] {
            assert!(!valid_runner_secret_name(bad), "{bad}");
        }
        assert!(valid_runner_secret_name(&"a".repeat(64)));
    }

    #[test]
    fn value_is_redacted() {
        let v = RunnerSecretValue::new(SecretString::from("hunter2".to_owned()));
        assert!(!format!("{v:?}").contains("hunter2"));
    }

    #[test]
    fn kind_round_trips() {
        use crate::sdk::CredentialKind;
        assert_eq!(CredentialKind::RunnerSecret.as_str(), "runner_secret");
        assert_eq!(
            CredentialKind::parse("runner_secret"),
            Some(CredentialKind::RunnerSecret)
        );
    }

    #[test]
    fn mail_references() {
        assert!(valid_mail_secret_reference("0192f3a4b5c67d8e"));
        assert!(valid_mail_secret_reference(
            "0192f3a4-b5c6-7d8e-9fa0-b1c2d3e4f507"
        ));
        for bad in [
            "",
            "abcdef0",
            "ABCDEF0123",
            "abc_def0123",
            "-abcdef0123",
            "abcdef0123-",
            "abcdefg123",
            &"a".repeat(65),
        ] {
            assert!(!valid_mail_secret_reference(bad), "{bad}");
        }
    }

    #[test]
    fn mail_value_is_redacted_and_kind_round_trips() {
        use crate::sdk::CredentialKind;
        let v = MailSecretValue::new(SecretString::from("hunter2".to_owned()));
        assert!(!format!("{v:?}").contains("hunter2"));
        assert_eq!(CredentialKind::MailSecret.as_str(), "mail_secret");
        assert_eq!(
            CredentialKind::parse("mail_secret"),
            Some(CredentialKind::MailSecret)
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Cloud servers (OV4d, plan D2)

/// The only image a Wrapt-made server is created from.
pub const CLOUD_IMAGE: &str = "ubuntu-24-04-x64";

/// A cloud provider configured on this server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudProviderInfo {
    /// The provider id (`digitalocean`).
    pub id: String,
    /// The provider's name for people.
    pub name: String,
    /// The scopes a connection can have: `org` (the company's account) and `user` (a person's own).
    pub scopes: Vec<ScopeKind>,
}

/// Who is calling [`CloudServers`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallCtx {
    /// A person acting: an organization connection, or a user connection they own.
    Person(UserId),
    /// The platform acting for a server it already holds a row for (the reconcile job): it may
    /// use exactly the connection it is given and nothing else.
    System {
        /// The connection the server row names.
        connection: ConnectionId,
    },
}

/// A connection a caller may use to create servers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudConnection {
    /// The connection id.
    pub id: ConnectionId,
    /// Organization or user connection.
    pub scope: ScopeKind,
    /// The account's name for people ("Example Team (ops@example.com)").
    pub label: String,
    /// The connection's state.
    pub state: Status,
    /// The owner of a user connection.
    pub owner: Option<UserId>,
}

/// A region a server can be created in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudRegion {
    /// The provider's id for it (`fra1`).
    pub slug: String,
    /// Its name for people.
    pub name: String,
}

/// A server size that can run a runner (at least 2 vCPUs and 4 GB).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CloudSize {
    /// The provider's id for it (`s-2vcpu-4gb`).
    pub slug: String,
    /// Virtual CPUs.
    pub vcpus: u32,
    /// Memory in megabytes.
    pub memory_mb: u32,
    /// Disk in gigabytes.
    pub disk_gb: u32,
    /// Price per hour, in US dollars.
    pub price_hourly: f64,
    /// Price per month, in US dollars.
    pub price_monthly: f64,
    /// The regions it is offered in.
    pub regions: Vec<String>,
}

/// What an account can create.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CloudChoices {
    /// The available regions.
    pub regions: Vec<CloudRegion>,
    /// The sizes with at least 2 vCPUs and 4 GB.
    pub sizes: Vec<CloudSize>,
}

/// A server to create. `user_data` is the cloud-init block that carries the one-time pairing
/// token: it never appears in `Debug` output or in a log line.
#[derive(Clone, PartialEq, Eq)]
pub struct CreateServer {
    /// The server's name.
    pub name: String,
    /// The region slug.
    pub region: String,
    /// The size slug.
    pub size: String,
    /// The image slug ([`CLOUD_IMAGE`]).
    pub image: String,
    /// The cloud-init block.
    pub user_data: String,
    /// The tags, used to find the server again after a lost answer.
    pub tags: Vec<String>,
}

impl CreateServer {
    /// A request for [`CLOUD_IMAGE`].
    #[must_use]
    pub fn new(
        name: impl Into<String>,
        region: impl Into<String>,
        size: impl Into<String>,
        user_data: impl Into<String>,
        tags: Vec<String>,
    ) -> Self {
        Self {
            name: name.into(),
            region: region.into(),
            size: size.into(),
            image: CLOUD_IMAGE.to_owned(),
            user_data: user_data.into(),
            tags,
        }
    }
}

impl fmt::Debug for CreateServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateServer")
            .field("name", &self.name)
            .field("region", &self.region)
            .field("size", &self.size)
            .field("image", &self.image)
            .field("user_data", &"[redacted]")
            .field("tags", &self.tags)
            .finish()
    }
}

/// Where a server is at the provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloudServerStatus {
    /// Being created.
    Creating,
    /// Running.
    Active,
    /// Powered off.
    Off,
    /// No longer there.
    Gone,
}

/// A server at the provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudServerRef {
    /// The provider's id for it.
    pub provider_ref: String,
    /// Where it is.
    pub status: CloudServerStatus,
    /// Its public IPv4 address, once it has one.
    pub public_ipv4: Option<String>,
}

/// What a [`CloudServers`] call can fail with. The texts are safe to show.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloudError {
    /// No cloud provider is set up on this server.
    #[error("no cloud provider is set up on this server")]
    Unconfigured,
    /// The connection does not exist or is not active.
    #[error("that cloud account is not connected")]
    ConnectionMissing,
    /// The connection belongs to another person.
    #[error("that cloud account belongs to someone else")]
    NotYours,
    /// The account's grant is gone: it must be connected again.
    #[error("the cloud account must be connected again")]
    NeedsReauth,
    /// The provider refused the request; `message` is the provider's own.
    #[error("the cloud provider refused the request: {message}")]
    Refused {
        /// The provider's message.
        message: String,
    },
    /// The provider's rate limit.
    #[error("the cloud provider is limiting requests; try again later")]
    RateLimited,
    /// The provider could not be reached, or failed.
    #[error("the cloud provider could not be reached")]
    Unreachable,
}

/// Creating and removing servers at a cloud provider (OV4d, plan D2). Threads is the only
/// caller. Every method checks, inside the integrations service, that the connection is active
/// and is either organization-scoped or owned by the acting person; the system actor may use
/// only the connection it is given.
#[wrapt_core::contract]
#[async_trait]
pub trait CloudServers: Send + Sync {
    /// The providers set up on this server, with their connect scopes.
    fn providers(&self) -> Vec<CloudProviderInfo>;

    /// The connections the caller may use: organization ones, and the caller's own user ones. The
    /// system actor picks nothing: it gets an empty list.
    ///
    /// # Errors
    /// [`CloudError::Unconfigured`] for a provider this server does not have.
    async fn usable(
        &self,
        cx: &CallCtx,
        provider: &str,
    ) -> Result<Vec<CloudConnection>, CloudError>;

    /// Whether the caller may use `conn`, without calling the provider, so a destructive request
    /// can be authorized before anything is committed.
    ///
    /// # Errors
    /// [`CloudError::NotYours`], [`ConnectionMissing`](CloudError::ConnectionMissing),
    /// [`NeedsReauth`](CloudError::NeedsReauth), [`Unconfigured`](CloudError::Unconfigured).
    async fn may_use(&self, cx: &CallCtx, conn: ConnectionId) -> Result<(), CloudError>;

    /// The regions and sizes the account offers.
    ///
    /// # Errors
    /// Any [`CloudError`].
    async fn choices(&self, cx: &CallCtx, conn: ConnectionId) -> Result<CloudChoices, CloudError>;

    /// Creates a server.
    ///
    /// # Errors
    /// Any [`CloudError`]; [`Refused`](CloudError::Refused) carries the provider's message.
    async fn create(
        &self,
        cx: &CallCtx,
        conn: ConnectionId,
        #[in_process = "the start script of a server holds a key"] req: CreateServer,
    ) -> Result<CloudServerRef, CloudError>;

    /// The server carrying `tag`, for a create whose answer was lost.
    ///
    /// # Errors
    /// Any [`CloudError`].
    async fn find_by_tag(
        &self,
        cx: &CallCtx,
        conn: ConnectionId,
        tag: &str,
    ) -> Result<Option<CloudServerRef>, CloudError>;

    /// The server `provider_ref`; `None` when it is gone.
    ///
    /// # Errors
    /// Any [`CloudError`].
    async fn get(
        &self,
        cx: &CallCtx,
        conn: ConnectionId,
        provider_ref: &str,
    ) -> Result<Option<CloudServerRef>, CloudError>;

    /// Destroys the server; a server that is already gone counts as done.
    ///
    /// # Errors
    /// Any [`CloudError`].
    async fn destroy(
        &self,
        cx: &CallCtx,
        conn: ConnectionId,
        provider_ref: &str,
    ) -> Result<(), CloudError>;

    /// Makes sure the cloud firewall `name` exists and protects the server `provider_ref`
    /// (plan D6): its only inbound rule opens `port` (TCP, from anywhere), and outbound traffic
    /// is open. `name` is the server's tag (it starts with an alphanumeric character). A firewall
    /// of that name that already exists is reused. Returns the firewall's id.
    ///
    /// The default answers [`CloudError::Unconfigured`], so an implementation without firewalls
    /// needs no code.
    ///
    /// # Errors
    /// Any [`CloudError`]; [`Refused`](CloudError::Refused) for a `provider_ref` the provider
    /// cannot take.
    async fn ensure_firewall(
        &self,
        _cx: &CallCtx,
        _conn: ConnectionId,
        _name: &str,
        _provider_ref: &str,
        _port: u16,
    ) -> Result<String, CloudError> {
        Err(CloudError::Unconfigured)
    }

    /// Removes every firewall named `name`; none counts as done.
    ///
    /// The default does nothing and answers `Ok`.
    ///
    /// # Errors
    /// Any [`CloudError`].
    async fn remove_firewall(
        &self,
        _cx: &CallCtx,
        _conn: ConnectionId,
        _name: &str,
    ) -> Result<(), CloudError> {
        Ok(())
    }

    /// Opens inbound TCP `port` (from anywhere) in the firewall named `name`, one rule
    /// (OV4g2 D8). Returns whether a rule was added: `false` when the port was open already, so
    /// the caller knows whether it has anything to take back. Nothing else in the firewall
    /// changes. A firewall that does not exist is [`CloudError::Refused`].
    ///
    /// The default answers [`CloudError::Unconfigured`].
    ///
    /// # Errors
    /// Any [`CloudError`].
    async fn open_firewall_port(
        &self,
        _cx: &CallCtx,
        _conn: ConnectionId,
        _name: &str,
        _port: u16,
    ) -> Result<bool, CloudError> {
        Err(CloudError::Unconfigured)
    }

    /// Takes back the inbound TCP `port` rule that [`open_firewall_port`](Self::open_firewall_port)
    /// added to the firewall named `name`; a port that is not open, or a firewall that is gone,
    /// counts as done.
    ///
    /// The default does nothing and answers `Ok`.
    ///
    /// # Errors
    /// Any [`CloudError`].
    async fn close_firewall_port(
        &self,
        _cx: &CallCtx,
        _conn: ConnectionId,
        _name: &str,
        _port: u16,
    ) -> Result<(), CloudError> {
        Ok(())
    }
}

/// [`CloudServers`] of a server with no cloud provider set up: nothing is offered and every call
/// answers [`CloudError::Unconfigured`].
#[derive(Debug, Clone, Copy, Default)]
pub struct NoCloudServers;

#[async_trait]
impl CloudServers for NoCloudServers {
    fn providers(&self) -> Vec<CloudProviderInfo> {
        Vec::new()
    }

    async fn usable(
        &self,
        _cx: &CallCtx,
        _provider: &str,
    ) -> Result<Vec<CloudConnection>, CloudError> {
        Err(CloudError::Unconfigured)
    }

    async fn may_use(&self, _cx: &CallCtx, _conn: ConnectionId) -> Result<(), CloudError> {
        Err(CloudError::Unconfigured)
    }

    async fn choices(
        &self,
        _cx: &CallCtx,
        _conn: ConnectionId,
    ) -> Result<CloudChoices, CloudError> {
        Err(CloudError::Unconfigured)
    }

    async fn create(
        &self,
        _cx: &CallCtx,
        _conn: ConnectionId,
        _req: CreateServer,
    ) -> Result<CloudServerRef, CloudError> {
        Err(CloudError::Unconfigured)
    }

    async fn find_by_tag(
        &self,
        _cx: &CallCtx,
        _conn: ConnectionId,
        _tag: &str,
    ) -> Result<Option<CloudServerRef>, CloudError> {
        Err(CloudError::Unconfigured)
    }

    async fn get(
        &self,
        _cx: &CallCtx,
        _conn: ConnectionId,
        _provider_ref: &str,
    ) -> Result<Option<CloudServerRef>, CloudError> {
        Err(CloudError::Unconfigured)
    }

    async fn destroy(
        &self,
        _cx: &CallCtx,
        _conn: ConnectionId,
        _provider_ref: &str,
    ) -> Result<(), CloudError> {
        Err(CloudError::Unconfigured)
    }
}
