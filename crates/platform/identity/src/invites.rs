//! Admin invites (ADR-0109): create, list, resend, revoke, preview and redeem.
//!
//! An invite binds one email address to a role. The token is 32 random bytes, `hrn_inv_` and
//! base64url; only its SHA-256 is stored. The raw token and the link exist only in the return
//! value of the call that created them ([`IssuedInvite`]): no table, event or log of identity holds
//! them. The state of an invite is derived from its columns and the clock, never stored.

use sqlx::{FromRow, query, query_as};
use uuid::Uuid;
use wrapt_authz::{require_admin, require_step_up};
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::principal::Role;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;

use crate::events::IdentityEvent;
use crate::model::SignInMethod;
use crate::password::SessionRequest;
use crate::password::policy::{self, PolicyViolation};
use crate::providers::{Preset, ProviderKind};
use crate::secrets::{b64, b64_32, plus, random, sha256};
use crate::sessions::{StartSession, Tier};
use crate::users::NewUser;
use crate::{Identity, IdentityError, NewSession, SCHEMA};

/// The prefix of an invite token.
pub const INVITE_PREFIX: &str = "hrn_inv_";
/// The most emails one create request holds.
pub const INVITE_BATCH_MAX: usize = 50;
/// The most invites one list page holds.
pub const INVITE_PAGE_MAX: u32 = 100;

/// Where an invite stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InviteState {
    /// Open and not yet expired.
    Pending,
    /// Open but past `expires_at`.
    Expired,
    /// Redeemed by the person it was for.
    Redeemed,
    /// Closed by an admin, by a resend or by a replacement.
    Revoked,
}

impl InviteState {
    /// The wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Expired => "expired",
            Self::Redeemed => "redeemed",
            Self::Revoked => "revoked",
        }
    }
}

impl std::str::FromStr for InviteState {
    type Err = IdentityError;

    fn from_str(s: &str) -> Result<Self, IdentityError> {
        match s {
            "pending" => Ok(Self::Pending),
            "expired" => Ok(Self::Expired),
            "redeemed" => Ok(Self::Redeemed),
            "revoked" => Ok(Self::Revoked),
            _ => Err(IdentityError::Invalid("unknown invite state")),
        }
    }
}

/// Why a revoked invite was closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InviteRevokeReason {
    /// An admin revoked it.
    Revoked,
    /// A resend replaced it.
    Resent,
    /// It had expired and a new invite for the address replaced it.
    Expired,
}

impl InviteRevokeReason {
    /// The wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Revoked => "revoked",
            Self::Resent => "resent",
            Self::Expired => "expired",
        }
    }

    fn parse(s: &str) -> Result<Self, IdentityError> {
        match s {
            "revoked" => Ok(Self::Revoked),
            "resent" => Ok(Self::Resent),
            "expired" => Ok(Self::Expired),
            _ => Err(IdentityError::Internal(
                "unknown revoke reason in the database",
            )),
        }
    }
}

/// What the admin asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InviteDelivery {
    /// The admin hands the link over.
    Link,
    /// The link is also emailed.
    Email,
}

impl InviteDelivery {
    /// The wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Link => "link",
            Self::Email => "email",
        }
    }

    fn parse(s: &str) -> Result<Self, IdentityError> {
        match s {
            "link" => Ok(Self::Link),
            "email" => Ok(Self::Email),
            _ => Err(IdentityError::Internal("unknown delivery in the database")),
        }
    }
}

/// An invite as the admin list and the sign-in see it. Never holds the token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invite {
    /// The id.
    pub id: Uuid,
    /// The invited address, lowercase.
    pub email: String,
    /// The role the invite grants.
    pub role: Role,
    /// The derived state.
    pub state: InviteState,
    /// Why it was revoked, when it was.
    pub revoke_reason: Option<InviteRevokeReason>,
    /// When it was created.
    pub created_at: Timestamp,
    /// When it expires.
    pub expires_at: Timestamp,
    /// When it was redeemed.
    pub redeemed_at: Option<Timestamp>,
    /// When it was revoked.
    pub revoked_at: Option<Timestamp>,
    /// The admin who invited.
    pub invited_by: UserId,
    /// The inviting admin's display name.
    pub invited_by_name: String,
    /// The user the redemption created.
    pub redeemed_user: Option<UserId>,
    /// That user's display name.
    pub redeemed_user_name: Option<String>,
    /// The invite this one replaced (a resend).
    pub resent_from: Option<Uuid>,
    /// What the admin asked for.
    pub delivery: InviteDelivery,
}

/// A way an invited person can sign in, as the invite page lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InviteMethod {
    /// `password` or `oidc`.
    pub kind: &'static str,
    /// The provider's URL-safe name (`password`, `google`, an admin's choice).
    pub slug: String,
    /// The name on the button.
    pub display_name: String,
}

/// An invite redemption with a password that did not go through.
#[derive(Debug)]
pub enum InvitePasswordFailure {
    /// The invite cannot be redeemed: unknown, used, revoked or expired. A user who already has
    /// the address answers as [`InviteRefusal::Unknown`]. Nothing was consumed.
    Refused(InviteRefusal),
    /// The password does not meet the policy; the invite is untouched.
    Policy(PolicyViolation),
    /// Password sign-in is off: `404`.
    Unavailable,
    /// Anything else.
    Error(IdentityError),
}

impl<E: Into<IdentityError>> From<E> for InvitePasswordFailure {
    fn from(error: E) -> Self {
        Self::Error(error.into())
    }
}

/// A redeemed invite: the new user and the password session.
#[derive(Debug)]
pub struct InvitePasswordRedeemed {
    /// The cookie to set and the session's details.
    pub session: NewSession,
    /// The new user.
    pub user_id: UserId,
}

/// A freshly created invite with its token: the only place the token ever exists.
#[derive(Clone, PartialEq, Eq)]
pub struct IssuedInvite {
    /// The invite.
    pub invite: Invite,
    /// The raw token (`hrn_inv_...`).
    pub token: String,
    /// `<public_origin>/invite#<token>`, or `<public_origin>/auth/invite/accept#<token>` on an
    /// instance whose only sign-in method is a password.
    pub link: String,
}

impl std::fmt::Debug for IssuedInvite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IssuedInvite")
            .field("invite", &self.invite.id)
            .finish_non_exhaustive()
    }
}

/// What a create request asks for.
#[derive(Debug, Clone)]
pub struct CreateInvites {
    /// The addresses, 1 to [`INVITE_BATCH_MAX`], as typed.
    pub emails: Vec<String>,
    /// The role every invite grants.
    pub role: Role,
    /// What the admin asked for.
    pub delivery: InviteDelivery,
}

/// What became of one address of a create request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateOutcomeKind {
    /// An invite was created.
    Invited,
    /// A user with the address exists, in any status.
    AlreadyAUser,
    /// An open, unexpired invite for the address exists (use resend).
    InvitePending,
    /// A member or admin invite for an address outside the Workspace domains.
    InvalidDomain,
    /// The text is not an email address.
    InvalidEmail,
}

impl CreateOutcomeKind {
    /// The wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Invited => "invited",
            Self::AlreadyAUser => "already_a_user",
            Self::InvitePending => "invite_pending",
            Self::InvalidDomain => "invalid_domain",
            Self::InvalidEmail => "invalid_email",
        }
    }
}

/// The result for one address, in request order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateOutcome {
    /// The address: lowercased when it parsed, as typed (trimmed) otherwise.
    pub email: String,
    /// What happened.
    pub kind: CreateOutcomeKind,
    /// The invite and its token, only for [`CreateOutcomeKind::Invited`].
    pub issued: Option<IssuedInvite>,
}

/// The position of an invite in the list: newest first, so the keyset continues below it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InviteKey {
    /// The invite's creation time.
    pub created_at: Timestamp,
    /// The invite's id.
    pub id: Uuid,
}

/// What a list asks for.
#[derive(Debug, Clone, Copy)]
pub struct InviteQuery {
    /// Only invites in this state.
    pub state: Option<InviteState>,
    /// Continue below this invite.
    pub after: Option<InviteKey>,
    /// The page size, 1 to [`INVITE_PAGE_MAX`].
    pub limit: u32,
}

/// A page of invites, newest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvitePage {
    /// The invites.
    pub invites: Vec<Invite>,
    /// The key to continue after, when more follow.
    pub next: Option<InviteKey>,
}

/// Why an invite cannot be redeemed (checked in this order).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InviteRefusal {
    /// No invite has this token.
    #[error("the invite is not valid")]
    Unknown,
    /// Already redeemed.
    #[error("the invite was already used")]
    Used,
    /// Revoked or replaced.
    #[error("the invite was revoked")]
    Revoked,
    /// Past its expiry.
    #[error("the invite expired")]
    Expired,
}

/// A redemption failed: the invite is not usable, or the database failed.
#[derive(Debug, thiserror::Error)]
pub enum RedeemFailure {
    /// The invite cannot be redeemed.
    #[error(transparent)]
    Refused(#[from] InviteRefusal),
    /// An identity failure.
    #[error(transparent)]
    Failed(#[from] IdentityError),
}

impl From<wrapt_db::DbError> for RedeemFailure {
    fn from(e: wrapt_db::DbError) -> Self {
        Self::Failed(e.into())
    }
}

impl From<sqlx::Error> for RedeemFailure {
    fn from(e: sqlx::Error) -> Self {
        Self::Failed(e.into())
    }
}

/// SHA-256 of the lowercased address, hex (what events and audit rows name an invitee by).
#[must_use]
pub fn email_sha256_hex(email: &str) -> String {
    hex(&sha256(email.trim().to_lowercase().as_bytes()))
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

/// Whether `token` has the shape of an invite token (no database read).
#[must_use]
pub fn invite_token_is_well_formed(token: &str) -> bool {
    token
        .strip_prefix(INVITE_PREFIX)
        .is_some_and(|body| b64_32(body).is_some())
}

/// The hash an invite is stored and looked up by: SHA-256 of the token. The login state carries
/// it through the Google round trip instead of the token.
#[doc(hidden)]
#[must_use]
pub fn invite_token_hash(token: &str) -> [u8; 32] {
    token_hash(token)
}

pub(crate) fn token_hash(token: &str) -> [u8; 32] {
    sha256(token.as_bytes())
}

fn new_token() -> Result<String, IdentityError> {
    Ok(format!("{INVITE_PREFIX}{}", b64(&random::<32>()?)))
}

/// A lowercased address, or `None` when the text is not one.
fn parse_email(raw: &str) -> Option<String> {
    let email = raw.trim().to_lowercase();
    let (local, domain) = email.split_once('@')?;
    let ok = email.len() <= 254
        && !local.is_empty()
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && !domain.contains('@')
        && !email.chars().any(|c| c.is_whitespace() || c.is_control());
    ok.then_some(email)
}

#[derive(FromRow)]
struct InviteRow {
    id: Uuid,
    email: String,
    role: String,
    created_by: Uuid,
    created_by_name: String,
    created_at: Timestamp,
    expires_at: Timestamp,
    redeemed_at: Option<Timestamp>,
    redeemed_user_id: Option<Uuid>,
    redeemed_user_name: Option<String>,
    revoked_at: Option<Timestamp>,
    revoke_reason: Option<String>,
    resent_from: Option<Uuid>,
    delivery: String,
}

const SELECT: &str = r#"SELECT i.id, i.email, i.role, i.created_by, cb.display_name AS created_by_name,
       i.created_at, i.expires_at, i.redeemed_at, i.redeemed_user_id,
       ru.display_name AS redeemed_user_name, i.revoked_at, i.revoke_reason, i.resent_from,
       i.delivery
FROM identity.invite i
JOIN identity."user" cb ON cb.id = i.created_by
LEFT JOIN identity."user" ru ON ru.id = i.redeemed_user_id"#;

fn state_of(row: &InviteRow, now: Timestamp) -> InviteState {
    if row.redeemed_at.is_some() {
        InviteState::Redeemed
    } else if row.revoked_at.is_some() {
        InviteState::Revoked
    } else if row.expires_at <= now {
        InviteState::Expired
    } else {
        InviteState::Pending
    }
}

fn invite_of(row: InviteRow, now: Timestamp) -> Result<Invite, IdentityError> {
    let state = state_of(&row, now);
    Ok(Invite {
        id: row.id,
        email: row.email,
        role: row
            .role
            .parse::<Role>()
            .map_err(|_| IdentityError::Internal("unknown role in the database"))?,
        state,
        revoke_reason: row
            .revoke_reason
            .as_deref()
            .map(InviteRevokeReason::parse)
            .transpose()?,
        created_at: row.created_at,
        expires_at: row.expires_at,
        redeemed_at: row.redeemed_at,
        revoked_at: row.revoked_at,
        invited_by: UserId::from_uuid(row.created_by),
        invited_by_name: row.created_by_name,
        redeemed_user: row.redeemed_user_id.map(UserId::from_uuid),
        redeemed_user_name: row.redeemed_user_name,
        resent_from: row.resent_from,
        delivery: InviteDelivery::parse(&row.delivery)?,
    })
}

/// The invite with `id`, locked when `lock`.
async fn load(
    tx: &mut Tx,
    id: Uuid,
    lock: bool,
    now: Timestamp,
) -> Result<Option<Invite>, IdentityError> {
    let sql = format!(
        "{SELECT} WHERE i.id = $1{}",
        if lock { " FOR UPDATE OF i" } else { "" }
    );
    let row: Option<InviteRow> = query_as(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
    row.map(|r| invite_of(r, now)).transpose()
}

/// The invite whose token hashes to `hash`, locked when `lock`.
pub(crate) async fn load_by_hash(
    tx: &mut Tx,
    hash: &[u8],
    lock: bool,
    now: Timestamp,
) -> Result<Option<Invite>, IdentityError> {
    let sql = format!(
        "{SELECT} WHERE i.token_hash = $1{}",
        if lock { " FOR UPDATE OF i" } else { "" }
    );
    let row: Option<InviteRow> = query_as(sqlx::AssertSqlSafe(sql))
        .bind(hash)
        .fetch_optional(&mut **tx)
        .await?;
    row.map(|r| invite_of(r, now)).transpose()
}

/// What `invite` may be redeemed as, in the order of ADR-0109 §3: used, revoked, expired.
pub(crate) fn check_redeemable(invite: &Invite) -> Result<(), InviteRefusal> {
    match invite.state {
        InviteState::Pending => Ok(()),
        InviteState::Redeemed => Err(InviteRefusal::Used),
        InviteState::Revoked => Err(InviteRefusal::Revoked),
        InviteState::Expired => Err(InviteRefusal::Expired),
    }
}

fn authorize(cx: &Ctx) -> Result<(), IdentityError> {
    require_admin(cx.principal())?;
    Ok(())
}

fn authorize_role(cx: &Ctx, role: Role) -> Result<(), IdentityError> {
    authorize(cx)?;
    if role == Role::Admin {
        require_step_up(cx.principal(), cx.now())?;
    }
    Ok(())
}

impl Identity {
    fn invite_ttl_secs(&self) -> i64 {
        i64::from(self.config().invites.ttl_hours) * 3_600
    }

    /// The link's path and fragment marker. The SPA's `/invite` page offers only Google, so it
    /// serves an instance whose single enabled method is Google (or none). Any other
    /// configuration (the password, another provider, or more than one method) opens the server
    /// page that lists every enabled method.
    async fn invite_link_base(&self) -> Result<String, IdentityError> {
        let origin = self.config().public_origin.as_str().trim_end_matches('/');
        let oidc: Vec<_> = self
            .effective_providers()
            .await?
            .into_iter()
            .filter(|p| p.kind == ProviderKind::Oidc && p.enabled)
            .collect();
        let password = self.password_enabled().await?;
        // With a web directory served the SPA's `/invite` page lists every method (OS6g).
        let spa = self.spa_shell().is_some()
            || match (oidc.as_slice(), password) {
                ([], false) => true,
                ([only], false) => only.preset == Some(Preset::Google),
                _ => false,
            };
        let path = if spa {
            "/invite"
        } else {
            "/auth/invite/accept"
        };
        Ok(format!("{origin}{path}#"))
    }

    /// The invite domain policy (ADR-0120 section 5), derived from `workspace_domains`: a
    /// non-empty list limits `member` and `admin` invites to those domains; an empty list (an
    /// instance with no company domain) allows any address. A guest is never limited.
    fn invite_domain_ok(&self, email: &str) -> bool {
        let domains = &self.config().workspace_domains;
        domains.is_empty()
            || email
                .rsplit_once('@')
                .is_some_and(|(_, domain)| domains.iter().any(|d| d == domain))
    }

    /// Creates an invite per address, each in its own transaction. Per address, in this order: the
    /// text must parse (`InvalidEmail`); for `member` and `admin` the domain must be a Workspace
    /// domain (`InvalidDomain`); a user with the address, in any status, answers `AlreadyAUser`;
    /// an open, unexpired invite answers `InvitePending`; an open but expired invite is closed
    /// with reason `expired` and replaced. A later duplicate of an address repeats the first
    /// outcome, or answers `InvitePending` when the first created an invite.
    ///
    /// The raw token and the link are in the returned [`IssuedInvite`] only.
    ///
    /// # Errors
    /// [`IdentityError::Authz`] (not an admin; `step_up_required` for an `admin` invite),
    /// [`IdentityError::Invalid`] for no emails or more than 50, or a database failure.
    #[tracing::instrument(skip_all, fields(count = request.emails.len()))]
    pub async fn create_invites(
        &self,
        cx: &Ctx,
        request: CreateInvites,
    ) -> Result<Vec<CreateOutcome>, IdentityError> {
        authorize_role(cx, request.role)?;
        if request.emails.is_empty() || request.emails.len() > INVITE_BATCH_MAX {
            return Err(IdentityError::Invalid("send 1 to 50 emails"));
        }
        let mut seen: Vec<(String, CreateOutcomeKind)> = Vec::new();
        let mut out = Vec::with_capacity(request.emails.len());
        for raw in &request.emails {
            let parsed = parse_email(raw);
            let key = parsed.clone().unwrap_or_else(|| raw.trim().to_owned());
            if let Some((_, first)) = seen.iter().find(|(e, _)| *e == key) {
                let kind = if *first == CreateOutcomeKind::Invited {
                    CreateOutcomeKind::InvitePending
                } else {
                    *first
                };
                out.push(CreateOutcome {
                    email: key,
                    kind,
                    issued: None,
                });
                continue;
            }
            let outcome = match parsed {
                None => CreateOutcome {
                    email: key.clone(),
                    kind: CreateOutcomeKind::InvalidEmail,
                    issued: None,
                },
                Some(email) => self.create_one(cx, &email, &request).await?,
            };
            seen.push((key, outcome.kind));
            out.push(outcome);
        }
        Ok(out)
    }

    async fn create_one(
        &self,
        cx: &Ctx,
        email: &str,
        request: &CreateInvites,
    ) -> Result<CreateOutcome, IdentityError> {
        let plain = |kind| CreateOutcome {
            email: email.to_owned(),
            kind,
            issued: None,
        };
        if request.role != Role::Guest && !self.invite_domain_ok(email) {
            return Ok(plain(CreateOutcomeKind::InvalidDomain));
        }
        let now = cx.now();
        let actor = cx.principal().user_id;
        let link_base = self.invite_link_base().await?;
        let mut tx = Tx::begin(self.db(), SCHEMA, cx).await?;
        // The instance row first (OV1b D8): in local mode nobody is invited.
        crate::local_owner::refuse_in_local_mode(&mut tx).await?;
        let user_exists: bool =
            sqlx::query_scalar(r#"SELECT EXISTS (SELECT 1 FROM identity."user" WHERE email = $1)"#)
                .bind(email)
                .fetch_one(&mut *tx)
                .await?;
        if user_exists {
            tx.rollback().await?;
            return Ok(plain(CreateOutcomeKind::AlreadyAUser));
        }
        let open: Option<(Uuid, Timestamp, String)> = query_as(
            "SELECT id, expires_at, role FROM identity.invite \
             WHERE email = $1 AND redeemed_at IS NULL AND revoked_at IS NULL FOR UPDATE",
        )
        .bind(email)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some((open_id, expires_at, open_role)) = open {
            if expires_at > now {
                tx.rollback().await?;
                return Ok(plain(CreateOutcomeKind::InvitePending));
            }
            query(
                "UPDATE identity.invite SET revoked_at = $2, revoked_by = $3, revoke_reason = 'expired' \
                 WHERE id = $1",
            )
            .bind(open_id)
            .bind(now)
            .bind(actor.as_uuid())
            .execute(&mut *tx)
            .await?;
            self.sink()
                .record(
                    &mut tx,
                    IdentityEvent::InviteRevoked {
                        invite_id: open_id,
                        role: open_role
                            .parse::<Role>()
                            .map_err(|_| IdentityError::Internal("unknown role in the database"))?,
                        email_sha256: email_sha256_hex(email),
                        reason: InviteRevokeReason::Expired.as_str().to_owned(),
                        by: actor,
                    },
                )
                .await?;
        }
        let issued = match self
            .insert_invite(
                &mut tx,
                cx,
                &link_base,
                (email, request.role),
                request.delivery,
                None,
            )
            .await
        {
            Ok(issued) => issued,
            Err(e) if e.is_unique_violation() => {
                // Another admin invited the address between our read and our insert.
                return Ok(plain(CreateOutcomeKind::InvitePending));
            }
            Err(e) => return Err(e),
        };
        // The first invite of the instance, remembered durably: the retention sweep deletes old
        // invite rows, so the rows alone cannot say it (OV5d).
        query("UPDATE identity.instance SET first_invite_at = $1 WHERE id AND first_invite_at IS NULL")
            .bind(now)
            .execute(&mut *tx)
            .await?;
        self.sink()
            .record(
                &mut tx,
                IdentityEvent::InviteCreated {
                    invite_id: issued.invite.id,
                    role: request.role,
                    email_sha256: email_sha256_hex(email),
                    by: actor,
                },
            )
            .await?;
        tx.commit().await?;
        Ok(CreateOutcome {
            email: email.to_owned(),
            kind: CreateOutcomeKind::Invited,
            issued: Some(issued),
        })
    }

    /// Whether the instance is still before its first invite: `first_invite_at` is unset and at
    /// most one active non-system person exists (OV5d, ADR-0125 section 7). The first invite
    /// checklist gates exactly this window.
    ///
    /// # Errors
    /// [`IdentityError::Authz`] (not an admin), or a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn first_invite_pending(&self, cx: &Ctx) -> Result<bool, IdentityError> {
        authorize(cx)?;
        let mut tx = Tx::begin(self.db(), SCHEMA, cx).await?;
        let pending: bool = sqlx::query_scalar(
            "SELECT i.first_invite_at IS NULL \
                AND (SELECT count(*) FROM identity.\"user\" u \
                      WHERE u.status = 'active' AND NOT u.is_system) <= 1 \
             FROM identity.instance i WHERE i.id",
        )
        .fetch_one(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(pending)
    }

    async fn insert_invite(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        link_base: &str,
        (email, role): (&str, Role),
        delivery: InviteDelivery,
        resent_from: Option<Uuid>,
    ) -> Result<IssuedInvite, IdentityError> {
        let now = cx.now();
        let actor = cx.principal().user_id;
        let token = new_token()?;
        let id = Uuid::now_v7();
        query(
            "INSERT INTO identity.invite \
             (id, email, role, token_hash, created_by, created_at, expires_at, resent_from, delivery) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(id)
        .bind(email)
        .bind(role.as_str())
        .bind(token_hash(&token).as_slice())
        .bind(actor.as_uuid())
        .bind(now)
        .bind(plus(now, self.invite_ttl_secs()))
        .bind(resent_from)
        .bind(delivery.as_str())
        .execute(&mut **tx)
        .await
        .map_err(IdentityError::from)?;
        let invite = load(tx, id, false, now)
            .await?
            .ok_or(IdentityError::Internal("the invite vanished"))?;
        Ok(IssuedInvite {
            link: format!("{link_base}{token}"),
            token,
            invite,
        })
    }

    /// The invites, newest first, optionally of one state.
    ///
    /// # Errors
    /// [`IdentityError::Authz`] (not an admin), [`IdentityError::Invalid`] for a limit outside
    /// 1 to 100, or a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn list_invites(
        &self,
        cx: &Ctx,
        q: InviteQuery,
    ) -> Result<InvitePage, IdentityError> {
        authorize(cx)?;
        if !(1..=INVITE_PAGE_MAX).contains(&q.limit) {
            return Err(IdentityError::Invalid("limit must be 1 to 100"));
        }
        let now = cx.now();
        let (after_at, after_id) = q
            .after
            .map_or((None, None), |k| (Some(k.created_at), Some(k.id)));
        let sql = format!(
            "{SELECT} WHERE ($2::text IS NULL \
                OR ($2 = 'redeemed' AND i.redeemed_at IS NOT NULL) \
                OR ($2 = 'revoked' AND i.revoked_at IS NOT NULL) \
                OR ($2 = 'pending' AND i.redeemed_at IS NULL AND i.revoked_at IS NULL AND i.expires_at > $1) \
                OR ($2 = 'expired' AND i.redeemed_at IS NULL AND i.revoked_at IS NULL AND i.expires_at <= $1)) \
             AND ($3::timestamptz IS NULL OR (i.created_at, i.id) < ($3, $4::uuid)) \
             ORDER BY i.created_at DESC, i.id DESC LIMIT $5"
        );
        let mut tx = Tx::begin(self.db(), SCHEMA, cx).await?;
        let rows: Vec<InviteRow> = query_as(sqlx::AssertSqlSafe(sql))
            .bind(now)
            .bind(q.state.map(InviteState::as_str))
            .bind(after_at)
            .bind(after_id)
            .bind(i64::from(q.limit) + 1)
            .fetch_all(&mut *tx)
            .await?;
        tx.rollback().await?;
        let mut invites = rows
            .into_iter()
            .map(|r| invite_of(r, now))
            .collect::<Result<Vec<_>, _>>()?;
        let more = invites.len() > q.limit as usize;
        invites.truncate(q.limit as usize);
        let next = if more {
            invites.last().map(|i| InviteKey {
                created_at: i.created_at,
                id: i.id,
            })
        } else {
            None
        };
        Ok(InvitePage { invites, next })
    }

    /// One invite by id.
    ///
    /// # Errors
    /// [`IdentityError::Authz`] (not an admin), [`IdentityError::NotFound`] or a database failure.
    pub async fn invite(&self, cx: &Ctx, id: Uuid) -> Result<Invite, IdentityError> {
        authorize(cx)?;
        let mut tx = Tx::begin(self.db(), SCHEMA, cx).await?;
        let invite = load(&mut tx, id, false, cx.now()).await?;
        tx.rollback().await?;
        invite.ok_or(IdentityError::NotFound)
    }

    /// Replaces a `pending` or `expired` invite with a new one (new token, new expiry,
    /// `resent_from` set); the old row becomes `revoked` with reason `resent`, in one
    /// transaction. Resending an `admin` invite needs step-up.
    ///
    /// # Errors
    /// [`IdentityError::Authz`], [`IdentityError::NotFound`], [`IdentityError::Conflict`] when the
    /// invite is redeemed or revoked, or a database failure.
    #[tracing::instrument(skip_all, fields(invite_id = %id))]
    pub async fn resend_invite(
        &self,
        cx: &Ctx,
        id: Uuid,
        delivery: InviteDelivery,
    ) -> Result<IssuedInvite, IdentityError> {
        authorize(cx)?;
        let now = cx.now();
        let actor = cx.principal().user_id;
        let link_base = self.invite_link_base().await?;
        let mut tx = Tx::begin(self.db(), SCHEMA, cx).await?;
        let old = load(&mut tx, id, true, now)
            .await?
            .ok_or(IdentityError::NotFound)?;
        if old.role == Role::Admin {
            require_step_up(cx.principal(), now)?;
        }
        if !matches!(old.state, InviteState::Pending | InviteState::Expired) {
            return Err(IdentityError::Conflict(
                "only a pending or expired invite can be resent",
            ));
        }
        query(
            "UPDATE identity.invite SET revoked_at = $2, revoked_by = $3, revoke_reason = 'resent' \
             WHERE id = $1",
        )
        .bind(id)
        .bind(now)
        .bind(actor.as_uuid())
        .execute(&mut *tx)
        .await?;
        let issued = self
            .insert_invite(
                &mut tx,
                cx,
                &link_base,
                (&old.email, old.role),
                delivery,
                Some(id),
            )
            .await?;
        self.sink()
            .record(
                &mut tx,
                IdentityEvent::InviteResent {
                    invite_id: issued.invite.id,
                    resent_from: id,
                    role: old.role,
                    email_sha256: email_sha256_hex(&old.email),
                    by: actor,
                },
            )
            .await?;
        tx.commit().await?;
        Ok(issued)
    }

    /// Revokes an invite that is not redeemed. A redeemed or already revoked invite is a conflict.
    ///
    /// # Errors
    /// [`IdentityError::Authz`], [`IdentityError::NotFound`], [`IdentityError::Conflict`] or a
    /// database failure.
    #[tracing::instrument(skip_all, fields(invite_id = %id))]
    pub async fn revoke_invite(&self, cx: &Ctx, id: Uuid) -> Result<Invite, IdentityError> {
        authorize(cx)?;
        let now = cx.now();
        let actor = cx.principal().user_id;
        let mut tx = Tx::begin(self.db(), SCHEMA, cx).await?;
        let old = load(&mut tx, id, true, now)
            .await?
            .ok_or(IdentityError::NotFound)?;
        if matches!(old.state, InviteState::Redeemed | InviteState::Revoked) {
            return Err(IdentityError::Conflict(
                "the invite is already redeemed or revoked",
            ));
        }
        query(
            "UPDATE identity.invite SET revoked_at = $2, revoked_by = $3, revoke_reason = 'revoked' \
             WHERE id = $1",
        )
        .bind(id)
        .bind(now)
        .bind(actor.as_uuid())
        .execute(&mut *tx)
        .await?;
        self.sink()
            .record(
                &mut tx,
                IdentityEvent::InviteRevoked {
                    invite_id: id,
                    role: old.role,
                    email_sha256: email_sha256_hex(&old.email),
                    reason: InviteRevokeReason::Revoked.as_str().to_owned(),
                    by: actor,
                },
            )
            .await?;
        let updated = load(&mut tx, id, false, now)
            .await?
            .ok_or(IdentityError::Internal("the invite vanished"))?;
        tx.commit().await?;
        Ok(updated)
    }

    /// The invite a token names, for the invite page: no authentication, nothing consumed.
    /// `None` for an unknown or malformed token (the caller answers both alike).
    ///
    /// # Errors
    /// A database failure.
    #[tracing::instrument(skip_all)]
    pub async fn preview_invite(&self, token: &str) -> Result<Option<Invite>, IdentityError> {
        if !invite_token_is_well_formed(token) {
            return Ok(None);
        }
        let cx = self.system_cx();
        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        let invite = load_by_hash(&mut tx, &token_hash(token), false, cx.now()).await?;
        tx.rollback().await?;
        Ok(invite)
    }

    /// Whether `email` (any case) has an open, unexpired invite. Used only for a person whose
    /// Google account verified that address, to tell them to open their link (SHL-FR-125).
    ///
    /// # Errors
    /// A database failure.
    #[doc(hidden)]
    pub async fn has_pending_invite_for(&self, email: &str) -> Result<bool, IdentityError> {
        let cx = self.system_cx();
        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        let found: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM identity.invite
                            WHERE email = $1 AND redeemed_at IS NULL AND revoked_at IS NULL
                              AND expires_at > $2)",
        )
        .bind(email.trim().to_lowercase())
        .bind(cx.now())
        .fetch_one(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(found)
    }

    /// The invite with `id` and its token hash, for the sign-in endpoints (the retry cookie
    /// names an invite by id, and a retry stores the hash in a fresh login state).
    ///
    /// # Errors
    /// A database failure.
    pub(crate) async fn invite_with_hash(
        &self,
        id: Uuid,
    ) -> Result<Option<(Invite, [u8; 32])>, IdentityError> {
        let cx = self.system_cx();
        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        let invite = load(&mut tx, id, false, cx.now()).await?;
        let hash: Option<Vec<u8>> =
            sqlx::query_scalar("SELECT token_hash FROM identity.invite WHERE id = $1")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?;
        tx.rollback().await?;
        Ok(invite
            .zip(hash)
            .and_then(|(i, h)| <[u8; 32]>::try_from(h).ok().map(|h| (i, h))))
    }

    /// The id of the invite whose token hashes to `hash`.
    ///
    /// # Errors
    /// A database failure.
    pub(crate) async fn invite_id_by_hash(
        &self,
        hash: &[u8],
    ) -> Result<Option<Uuid>, IdentityError> {
        let cx = self.system_cx();
        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        let id = sqlx::query_scalar("SELECT id FROM identity.invite WHERE token_hash = $1")
            .bind(hash)
            .fetch_optional(&mut *tx)
            .await?;
        tx.rollback().await?;
        Ok(id)
    }

    /// The invite with `id`.
    ///
    /// # Errors
    /// A database failure.
    pub(crate) async fn invite_by_id(&self, id: Uuid) -> Result<Option<Invite>, IdentityError> {
        Ok(self.invite_with_hash(id).await?.map(|(i, _)| i))
    }

    /// The sign-in methods an invited person can use now: the password when it is on, then every
    /// enabled OIDC provider (Google included), in the registry's order.
    ///
    /// # Errors
    /// A database failure.
    pub async fn invite_methods(&self) -> Result<Vec<InviteMethod>, IdentityError> {
        let password = self.password_enabled().await?;
        let mut out = Vec::new();
        if password {
            out.push(InviteMethod {
                kind: "password",
                slug: "password".to_owned(),
                display_name: "Password".to_owned(),
            });
        }
        for p in self.effective_providers().await? {
            if p.kind == ProviderKind::Oidc && p.enabled {
                out.push(InviteMethod {
                    kind: "oidc",
                    slug: p.slug,
                    display_name: p.display_name,
                });
            }
        }
        Ok(out)
    }

    /// Redeems the invite `token` names with a password the person sets, in one transaction:
    /// the invite row is locked, a used, revoked or expired invite is refused (in that order), a
    /// user who already has the address refuses as unknown, and then the user is created (the
    /// invite's role and inviter, gated like the sign-in path), the password credential stored, the
    /// invite redeemed and both events recorded. A password session starts after the commit.
    /// Holding the token the admin delivered is the proof of the address (ADR-0120 section 5).
    /// Two concurrent redemptions: exactly one wins. Nothing is consumed by a refusal.
    ///
    /// # Errors
    /// [`InvitePasswordFailure`].
    #[tracing::instrument(skip_all)]
    pub async fn redeem_invite_with_password(
        &self,
        token: &str,
        display_name: Option<&str>,
        password: &str,
        request: &SessionRequest<'_>,
    ) -> Result<InvitePasswordRedeemed, InvitePasswordFailure> {
        if !self.password_enabled().await? {
            return Err(InvitePasswordFailure::Unavailable);
        }
        if !invite_token_is_well_formed(token) {
            return Err(InvitePasswordFailure::Refused(InviteRefusal::Unknown));
        }
        let cx = self.system_cx();
        let now = cx.now();
        let hash = token_hash(token);
        // Read first, so a refusal or a weak password costs no hash and keeps the invite.
        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        let found = load_by_hash(&mut tx, &hash, false, now).await?;
        tx.rollback().await?;
        let invite = found.ok_or(InvitePasswordFailure::Refused(InviteRefusal::Unknown))?;
        check_redeemable(&invite).map_err(InvitePasswordFailure::Refused)?;
        policy::check_min(
            password,
            &invite.email,
            self.config().password.min_length as usize,
        )
        .map_err(InvitePasswordFailure::Policy)?;
        let password_hash = self.password_hasher().hash(password).await?;
        let gated = invite.role != Role::Guest && self.any_step_required().await;

        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        // The instance row first (OV1b D8): in local mode nobody joins, and the answer is the
        // uniform one for an invite that cannot be redeemed.
        if crate::setup::lock_local_mode(&mut tx).await?.is_some() {
            tx.rollback().await?;
            return Err(InvitePasswordFailure::Refused(InviteRefusal::Unknown));
        }
        // The same order as the sign-in path: the invite row first, so two redemptions serialise
        // and the second sees it used.
        let invite = load_by_hash(&mut tx, &hash, true, now)
            .await?
            .ok_or(InvitePasswordFailure::Refused(InviteRefusal::Unknown))?;
        check_redeemable(&invite).map_err(InvitePasswordFailure::Refused)?;
        let created = self
            .create_user_in_tx(
                &mut tx,
                &NewUser {
                    email: &invite.email,
                    google_sub: None,
                    name: display_name.map(str::trim).filter(|n| !n.is_empty()),
                    picture: None,
                    role: invite.role,
                    invited_by: Some(invite.invited_by),
                    gated,
                },
                now,
            )
            .await?;
        let Some(user) = created else {
            // The address became a user meanwhile: one answer, nothing consumed.
            tx.rollback().await?;
            return Err(InvitePasswordFailure::Refused(InviteRefusal::Unknown));
        };
        query(
            "INSERT INTO identity.credential (user_id, kind, hash, version, created_at)
             VALUES ($1, 'password', $2, 1, $3)",
        )
        .bind(user.id.as_uuid())
        .bind(&password_hash)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        self.redeem_in_tx(&mut tx, &invite, user.id, now).await?;
        self.sink()
            .record(
                &mut tx,
                IdentityEvent::UserProvisioned {
                    user_id: user.id,
                    role: user.role,
                },
            )
            .await?;
        let (session, rotated) = self
            .start_session_in(
                &mut tx,
                StartSession {
                    user_id: user.id,
                    method: SignInMethod::Password,
                    auth_time: Some(now),
                    presented: request.presented,
                    ip: request.ip,
                    user_agent: request.user_agent,
                    provider_id: None,
                },
                Tier::plain(),
            )
            .await?;
        tx.commit().await?;
        if let Some(user) = rotated {
            self.evict_user(user);
        }
        Ok(InvitePasswordRedeemed {
            session,
            user_id: user.id,
        })
    }

    /// Marks `invite` redeemed by `user` inside `tx` (the invite row is locked by the caller) and
    /// records `InviteRedeemed`. Sign-in provisioning calls this in the transaction that creates
    /// the user.
    pub(crate) async fn redeem_in_tx(
        &self,
        tx: &mut Tx,
        invite: &Invite,
        user: UserId,
        now: Timestamp,
    ) -> Result<(), IdentityError> {
        query("UPDATE identity.invite SET redeemed_at = $2, redeemed_user_id = $3 WHERE id = $1")
            .bind(invite.id)
            .bind(now)
            .bind(user.as_uuid())
            .execute(&mut **tx)
            .await?;
        self.sink()
            .record(
                tx,
                IdentityEvent::InviteRedeemed {
                    invite_id: invite.id,
                    user_id: user,
                    role: invite.role,
                    email_sha256: email_sha256_hex(&invite.email),
                    invited_by: invite.invited_by,
                },
            )
            .await
    }

    /// Redeems the invite `token` names for the existing user `user`: locks the invite row,
    /// checks it is `pending` (used, revoked, expired, in that order, else unknown) and records
    /// the redemption in one transaction. Two concurrent redemptions: exactly one wins.
    ///
    /// Sign-in provisioning redeems inside the transaction that creates the user; this entry
    /// point exists for callers that already hold the user, and for tests.
    ///
    /// # Errors
    /// [`RedeemFailure::Refused`] with the [`InviteRefusal`], or [`RedeemFailure::Failed`].
    #[doc(hidden)]
    #[tracing::instrument(skip_all)]
    pub async fn redeem_invite(&self, token: &str, user: UserId) -> Result<Invite, RedeemFailure> {
        if !invite_token_is_well_formed(token) {
            return Err(InviteRefusal::Unknown.into());
        }
        let cx = self.system_cx();
        let now = cx.now();
        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        let invite = load_by_hash(&mut tx, &token_hash(token), true, now)
            .await?
            .ok_or(InviteRefusal::Unknown)?;
        check_redeemable(&invite)?;
        self.redeem_in_tx(&mut tx, &invite, user, now).await?;
        let redeemed = load(&mut tx, invite.id, false, now)
            .await?
            .ok_or(IdentityError::Internal("the invite vanished"))?;
        tx.commit().await?;
        Ok(redeemed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_have_the_prefix_and_a_43_character_body() {
        let t = new_token().unwrap();
        assert!(t.starts_with("hrn_inv_"));
        assert_eq!(t.len(), 8 + 43);
        assert!(invite_token_is_well_formed(&t));
        assert!(!invite_token_is_well_formed("hrn_inv_short"));
        assert!(!invite_token_is_well_formed(
            &t.replace("hrn_inv_", "hrn_pat_")
        ));
    }

    #[test]
    fn emails_parse_to_lowercase_or_not_at_all() {
        assert_eq!(
            parse_email(" Lena.Brandt@Wrapt.Example ").as_deref(),
            Some("lena.brandt@wrapt.example")
        );
        for bad in [
            "",
            "nobody",
            "a@b",
            "@wrapt.example",
            "a b@wrapt.example",
            "a@@wrapt.example",
        ] {
            assert_eq!(parse_email(bad), None, "{bad}");
        }
    }
}
