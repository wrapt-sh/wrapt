//! Who may create an account (OS6d, ADR-0120 sections 4 and 5): the sign-up policy, the
//! requests that wait for an admin and the one transactional admission function that caps them.
//!
//! The policy is a singleton in identity (the settings store is statically typed and identity
//! cannot read the shell's settings). A missing row means [`SignupMode::Invite`], today's
//! behaviour. An invite works in every mode; the mode only decides what a person with **no user
//! and no invite** gets.

use std::fmt;
use std::str::FromStr;

use futures_core::future::BoxFuture;
use sqlx::FromRow;
use uuid::Uuid;
use wrapt_authz::{require_admin, require_step_up};
use wrapt_core::id::UserId;
use wrapt_core::principal::Role;
use wrapt_core::time::Timestamp;
use wrapt_core::{Ctx, Version, VersionConflict};
use wrapt_db::{DbError, Tx};

use crate::events::IdentityEvent;
use crate::providers::ProviderKind;
use crate::{Identity, IdentityError, SCHEMA};

/// The most `pending` requests the queue holds. A request beyond it is refused, nothing filed.
pub const PENDING_CAP: i64 = 100;
/// The most domains a policy lists.
pub const DOMAINS_MAX: usize = 50;
/// How long a request row is kept (a `pending` or `denied` one; an `unconfirmed` one lives 24
/// hours): 30 days.
pub(crate) const REQUEST_RETENTION_SECS: i64 = 30 * 24 * 3600;

/// Who may create an account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SignupMode {
    /// Only an invited person (today, the default).
    Invite,
    /// A verified address on a listed domain creates its own account.
    Domain,
    /// A verified person files a request; an admin approves it.
    Approval,
    /// Nobody signs up; invites still work.
    Closed,
}

impl SignupMode {
    /// The wire and storage name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Invite => "invite",
            Self::Domain => "domain",
            Self::Approval => "approval",
            Self::Closed => "closed",
        }
    }

    /// Whether a person signs themselves up in this mode (`domain` or `approval`).
    #[must_use]
    pub const fn is_self_service(self) -> bool {
        matches!(self, Self::Domain | Self::Approval)
    }
}

impl fmt::Display for SignupMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for SignupMode {
    type Err = IdentityError;

    fn from_str(s: &str) -> Result<Self, IdentityError> {
        match s {
            "invite" => Ok(Self::Invite),
            "domain" => Ok(Self::Domain),
            "approval" => Ok(Self::Approval),
            "closed" => Ok(Self::Closed),
            _ => Err(IdentityError::Internal(
                "unknown sign-up mode in the database",
            )),
        }
    }
}

/// The instance's sign-up policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignupPolicy {
    /// The mode.
    pub mode: SignupMode,
    /// The domains `domain` mode admits: lowercase, deduplicated, at most [`DOMAINS_MAX`].
    pub domains: Vec<String>,
    /// The role a `domain` sign-up gets: `member` or `guest`.
    pub domain_role: Role,
    /// The `If-Match` revision. 1 while no row exists (the default policy).
    pub revision: i64,
    /// The admin who last changed it.
    pub updated_by: Option<UserId>,
    /// When it was last changed; `None` while no row exists.
    pub updated_at: Option<Timestamp>,
}

impl SignupPolicy {
    /// The policy of an instance that never changed it.
    #[must_use]
    pub fn default_policy() -> Self {
        Self {
            mode: SignupMode::Invite,
            domains: Vec::new(),
            domain_role: Role::Member,
            revision: 1,
            updated_by: None,
            updated_at: None,
        }
    }

    /// Whether `email` is on a listed domain (exact, case-insensitive; no subdomains).
    #[must_use]
    pub fn admits_domain_of(&self, email: &str) -> bool {
        email
            .trim()
            .rsplit_once('@')
            .is_some_and(|(_, d)| self.domains.iter().any(|x| x.eq_ignore_ascii_case(d)))
    }
}

/// A change to the policy: every `None` field stays as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpdateSignupPolicy {
    /// The new mode.
    pub mode: Option<SignupMode>,
    /// The new domain list (replaces the old one).
    pub domains: Option<Vec<String>>,
    /// The new domain role: `member` or `guest`.
    pub domain_role: Option<Role>,
}

/// What a [`SignupNotifier`] is given. `Debug` omits the address and the link.
#[derive(Clone)]
pub struct SignupNotice {
    /// The request row's id (for logs).
    pub request_id: Uuid,
    /// A key that is the same for one link and different for every new link: a repeat request
    /// keeps the row but rotates the token, so a mail needs its own delivery key. Derived from
    /// the token's hash; the token cannot be recovered from it.
    pub delivery_key: String,
    /// Where to send it: the address that asked.
    pub to: String,
    /// The confirmation link with the token in its fragment. Never log it.
    pub link: String,
    /// When the link stops working.
    pub expires_at: Timestamp,
}

impl fmt::Debug for SignupNotice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SignupNotice")
            .field("request_id", &self.request_id)
            .field("delivery_key", &self.delivery_key)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// Delivers a sign-up confirmation link. Identity cannot depend on the mail crate, so the
/// composition root implements this over the platform mail service and installs it always and it
/// answers [`SignupNotifier::available`]: "mail is configured" means "a notifier is available". A failure is the implementation's
/// to log (without the address or the link): the request's answer never changes.
pub trait SignupNotifier: Send + Sync {
    /// Whether links can be delivered right now. Identity treats an unavailable notifier as no
    /// notifier (mail off), so the answer may change at run time without a restart.
    fn available(&self) -> bool {
        true
    }

    /// Sends the link to `notice.to`.
    fn notify<'a>(&'a self, notice: &'a SignupNotice) -> BoxFuture<'a, ()>;
}

/// What a person asks the shared admission function for.
#[derive(Debug, Clone, Copy)]
pub enum Admit<'a> {
    /// A verified OIDC identity of `email` asks to join (files a `pending` request).
    Oidc {
        /// The address, any case.
        email: &'a str,
    },
    /// The emailed confirmation of request `request_id` moves it from `unconfirmed` to `pending`.
    Mail {
        /// The `unconfirmed` request.
        request_id: Uuid,
    },
}

/// The answer of [`admission`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admission {
    /// A request is now `pending` because of this call.
    Filed(Uuid),
    /// The person's request was already `pending`; nothing changed, even when the queue is full.
    Existing(Uuid),
    /// An admin denied this person lately; they stay quietly refused until the row is swept.
    Denied,
    /// The queue holds [`PENDING_CAP`] requests and this person is not among them; nothing filed.
    Full,
}

#[derive(FromRow)]
struct PolicyRow {
    mode: String,
    domains: Vec<String>,
    domain_role: String,
    revision: i64,
    updated_by: Option<Uuid>,
    updated_at: Timestamp,
}

impl TryFrom<PolicyRow> for SignupPolicy {
    type Error = IdentityError;

    fn try_from(r: PolicyRow) -> Result<Self, IdentityError> {
        Ok(Self {
            mode: r.mode.parse()?,
            domains: r.domains,
            domain_role: r
                .domain_role
                .parse::<Role>()
                .map_err(|_| IdentityError::Internal("unknown role in the database"))?,
            revision: r.revision,
            updated_by: r.updated_by.map(UserId::from_uuid),
            updated_at: Some(r.updated_at),
        })
    }
}

const POLICY_COLUMNS: &str = "mode, domains, domain_role, revision, updated_by, updated_at";

/// The stored policy, or the default when there is no row. `lock` takes the row `FOR NO KEY UPDATE`.
pub(crate) async fn load_policy(tx: &mut Tx, lock: bool) -> Result<SignupPolicy, IdentityError> {
    let sql = format!(
        "SELECT {POLICY_COLUMNS} FROM identity.signup_policy{}",
        if lock { " FOR NO KEY UPDATE" } else { "" }
    );
    let row = sqlx::query_as::<_, PolicyRow>(sqlx::AssertSqlSafe(sql))
        .fetch_optional(&mut **tx)
        .await?;
    row.map_or_else(
        || Ok(SignupPolicy::default_policy()),
        SignupPolicy::try_from,
    )
}

/// Reads need the admin role; a member learns nothing (`not_found`, ADR-0004).
pub(crate) fn authorize_read(cx: &Ctx) -> Result<(), IdentityError> {
    require_admin(cx.principal()).map_err(|_| IdentityError::NotFound)
}

/// Changes need the admin role and a fresh browser sign-in.
pub(crate) fn authorize_write(cx: &Ctx) -> Result<(), IdentityError> {
    authorize_read(cx)?;
    require_step_up(cx.principal(), cx.now())?;
    Ok(())
}

/// A domain's canonical form, or `Invalid`: lowercase, no trailing dot, at least two labels of
/// letters, digits and inner hyphens.
fn normalise_domain(raw: &str) -> Result<String, IdentityError> {
    let d = raw.trim().trim_end_matches('.').to_lowercase();
    let label_ok = |l: &str| {
        (1..=63).contains(&l.len())
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    };
    if d.len() > 253 || d.split('.').count() < 2 || !d.split('.').all(label_ok) {
        return Err(IdentityError::Invalid("a domain is not a valid host name"));
    }
    Ok(d)
}

fn normalise_domains(list: &[String]) -> Result<Vec<String>, IdentityError> {
    let mut out: Vec<String> = Vec::new();
    for raw in list {
        let d = normalise_domain(raw)?;
        if !out.contains(&d) {
            out.push(d);
        }
    }
    if out.len() > DOMAINS_MAX {
        return Err(IdentityError::Invalid("too many sign-up domains"));
    }
    Ok(out)
}

/// `now` plus `secs` seconds.
pub(crate) fn after(now: Timestamp, secs: i64) -> Result<Timestamp, IdentityError> {
    now.as_jiff()
        .checked_add(jiff::SignedDuration::from_secs(secs))
        .map(Timestamp::from_jiff)
        .map_err(|_| IdentityError::Internal("a request expiry is out of range"))
}

impl Identity {
    /// Registers how a sign-up confirmation link is delivered (the app's mail service), once at
    /// composition and only when mail is on. Replaces any earlier notifier.
    pub fn set_signup_notifier(&self, notifier: std::sync::Arc<dyn SignupNotifier>) {
        self.install_signup_notifier(notifier);
    }

    /// The policy for an admin.
    ///
    /// # Errors
    /// [`IdentityError::NotFound`] for anyone but an admin; a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn get_signup_policy(&self, cx: &Ctx) -> Result<SignupPolicy, IdentityError> {
        authorize_read(cx)?;
        self.current_signup_policy().await
    }

    /// The policy as the sign-in path sees it (the mode is public: it decides what the sign-in
    /// page offers). No row means [`SignupMode::Invite`]. Reads only.
    ///
    /// # Errors
    /// A database failure.
    pub async fn current_signup_policy(&self) -> Result<SignupPolicy, IdentityError> {
        let cx = self.system_cx();
        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        let policy = load_policy(&mut tx, false).await?;
        tx.rollback().await?;
        Ok(policy)
    }

    /// Whether some way to verify an address exists (ADR-0120 section 5): a mail notifier is
    /// installed **and** password sign-in is on (the person must be able to sign in afterwards),
    /// or an enabled provider is trusted for email.
    ///
    /// # Errors
    /// A database failure.
    pub async fn signup_verification_available(&self) -> Result<bool, IdentityError> {
        let providers = self.effective_providers().await?;
        let password = providers
            .iter()
            .find(|p| p.kind == ProviderKind::Password)
            .map_or(self.config().password.enabled, |p| p.enabled);
        let trusted = providers
            .iter()
            .any(|p| p.kind == ProviderKind::Oidc && p.enabled && p.trusted_for_email);
        Ok((self.signup_notifier().is_some() && password) || trusted)
    }

    /// Changes the fields named in `update`. Needs an admin and a fresh sign-in. With `if_match`,
    /// a stale revision is a `version_conflict`, checked under the row lock. `domain` and
    /// `approval` are refused (`Conflict("verification_unavailable")`) while no way to verify an
    /// address exists. A change that alters nothing writes nothing.
    ///
    /// # Errors
    /// [`IdentityError::NotFound`] (not an admin), `step_up_required`, [`IdentityError::Invalid`]
    /// for a bad domain or role, [`IdentityError::Conflict`], a version conflict or a database
    /// failure.
    #[tracing::instrument(skip_all)]
    pub async fn set_signup_policy(
        &self,
        cx: &Ctx,
        update: UpdateSignupPolicy,
        if_match: Option<Version>,
    ) -> Result<SignupPolicy, IdentityError> {
        authorize_write(cx)?;
        let domains = update
            .domains
            .as_deref()
            .map(normalise_domains)
            .transpose()?;
        if let Some(role) = update.domain_role
            && !matches!(role, Role::Member | Role::Guest)
        {
            return Err(IdentityError::Invalid("the domain role is member or guest"));
        }
        if update.mode.is_some_and(SignupMode::is_self_service)
            && !self.signup_verification_available().await?
        {
            return Err(IdentityError::Conflict("verification_unavailable"));
        }

        let now = cx.now();
        let mut tx = Tx::begin(self.db(), SCHEMA, cx).await?;
        // Opening sign-up to anything but `closed` admits people: not in local mode (OV1b D8).
        if update.mode.is_some_and(|m| m != SignupMode::Closed) {
            crate::local_owner::refuse_in_local_mode(&mut tx).await?;
        }
        // The default row, so there is something to lock and revise; revision 1 is what a read
        // of the missing row reported.
        sqlx::query(
            "INSERT INTO identity.signup_policy (updated_at) VALUES ($1) ON CONFLICT DO NOTHING",
        )
        .bind(now)
        .execute(&mut *tx)
        .await?;
        let current = load_policy(&mut tx, true).await?;
        if let Some(expected) = if_match
            && expected.get() != current.revision
        {
            let actual = Version::try_from(current.revision)
                .map_err(|_| IdentityError::Internal("a stored revision is not valid"))?;
            return Err(DbError::VersionConflict(VersionConflict { expected, actual }).into());
        }
        let mode = update.mode.unwrap_or(current.mode);
        let new_domains = domains.unwrap_or_else(|| current.domains.clone());
        let role = update.domain_role.unwrap_or(current.domain_role);
        if mode == current.mode && new_domains == current.domains && role == current.domain_role {
            tx.rollback().await?;
            return Ok(current);
        }
        sqlx::query(
            "UPDATE identity.signup_policy
             SET mode = $1, domains = $2, domain_role = $3, revision = revision + 1,
                 updated_by = $4, updated_at = $5",
        )
        .bind(mode.as_str())
        .bind(&new_domains)
        .bind(role.as_str())
        .bind(cx.principal().user_id.as_uuid())
        .bind(now)
        .execute(&mut *tx)
        .await?;
        self.sink()
            .record(
                &mut tx,
                IdentityEvent::SignupModeChanged {
                    from: current.mode,
                    to: mode,
                    domain_count: new_domains.len(),
                    domain_role: role,
                    by: cx.principal().user_id,
                },
            )
            .await?;
        let stored = load_policy(&mut tx, false).await?;
        tx.commit().await?;
        Ok(stored)
    }
}

/// The one transactional admission to the approval queue, used by the OIDC path and by the mail
/// confirmation. It takes the identity lock (so two admissions at 99 admit exactly one), counts
/// `pending` rows against [`PENDING_CAP`] and admits; a person whose request is already `pending`
/// gets it back unchanged even when the queue is full. Records no event: the caller does, in the
/// same transaction, for [`Admission::Filed`].
///
/// # Errors
/// [`IdentityError::NotFound`] when a mail request is not `unconfirmed` and not `pending`; a
/// database failure.
pub async fn admission(
    tx: &mut Tx,
    now: Timestamp,
    admit: Admit<'_>,
) -> Result<Admission, IdentityError> {
    crate::locks::lock(tx).await?;
    let (hash, email) = match admit {
        Admit::Oidc { email } => {
            let email = email.trim().to_lowercase();
            (
                Some(crate::secrets::sha256(email.as_bytes()).to_vec()),
                email,
            )
        }
        Admit::Mail { .. } => (None, String::new()),
    };
    let row: Option<(Uuid, String)> = match admit {
        Admit::Oidc { .. } => {
            sqlx::query_as(
                "SELECT id, status FROM identity.signup_request
                 WHERE email_hash = $1
                   AND (status IN ('unconfirmed', 'pending') OR (status = 'denied' AND expires_at > $2))
                 ORDER BY requested_at DESC LIMIT 1 FOR UPDATE",
            )
            .bind(&hash)
            .bind(now)
            .fetch_optional(&mut **tx)
            .await?
        }
        Admit::Mail { request_id } => {
            sqlx::query_as(
                "SELECT id, status FROM identity.signup_request WHERE id = $1 FOR UPDATE",
            )
            .bind(request_id)
            .fetch_optional(&mut **tx)
            .await?
        }
    };
    match &row {
        Some((id, status)) if status == "pending" => return Ok(Admission::Existing(*id)),
        Some((_, status)) if status == "denied" => return Ok(Admission::Denied),
        Some((_, status)) if status == "approved" => return Err(IdentityError::NotFound),
        _ => {}
    }
    let pending: i64 =
        sqlx::query_scalar("SELECT count(*) FROM identity.signup_request WHERE status = 'pending'")
            .fetch_one(&mut **tx)
            .await?;
    if pending >= PENDING_CAP {
        return Ok(Admission::Full);
    }
    let expires = after(now, REQUEST_RETENTION_SECS)?;
    if let Some((id, _)) = row {
        // An unconfirmed row (a mail request, or one an OIDC sign-in found for the same address)
        // becomes pending: the confirmation token is spent.
        sqlx::query(
            "UPDATE identity.signup_request
             SET status = 'pending', token_hash = NULL, confirmed_at = $2, expires_at = $3
             WHERE id = $1",
        )
        .bind(id)
        .bind(now)
        .bind(expires)
        .execute(&mut **tx)
        .await?;
        return Ok(Admission::Filed(id));
    }
    let Admit::Oidc { .. } = admit else {
        return Err(IdentityError::NotFound);
    };
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO identity.signup_request
             (id, email_hash, email, source, status, requested_at, confirmed_at, expires_at)
         VALUES ($1, $2, $3, 'oidc', 'pending', $4, $4, $5)",
    )
    .bind(id)
    .bind(&hash)
    .bind(&email)
    .bind(now)
    .bind(expires)
    .execute(&mut **tx)
    .await?;
    Ok(Admission::Filed(id))
}
