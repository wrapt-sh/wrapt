//! Users: JIT provisioning from a verified Google identity, seeds and reads (plan D7).

use std::collections::HashMap;

use sqlx::{query_as, query_scalar};
use uuid::Uuid;
use wrapt_authz::require_admin;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Role, SYSTEM_USER_ID};
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;

use crate::events::IdentityEvent;
use crate::invites::InviteRefusal;
use crate::model::{IdentityOrigin, SeedUser, User, UserStatus, VerifiedIdentity};
use crate::signup::{Admission, Admit, SignupMode};
use crate::{Identity, IdentityError, Refusal, SCHEMA};

/// How often a first sign-in is retried after losing a race on a unique index.
const PROVISION_ATTEMPTS: usize = 5;

/// The conflict a provisioning attempt raises when another sign-in linked the subject to a
/// different user first: the attempt rolls back and runs again, and the retry finds the link.
const LINK_RACE: &str = "identity_link_race";
/// The longest handle without its `@`.
const HANDLE_MAX: usize = 39;

/// What the sign-up mode decided for a person with no user and no invite.
enum SignupDecision {
    /// Create the user with this role.
    Create(Role),
    /// Refuse; nothing is kept.
    Refuse(Refusal),
    /// Refuse the sign-in but commit the request filed in this transaction.
    FileAndRefuse(Refusal),
}

/// A `identity."user"` row.
#[derive(sqlx::FromRow)]
pub(crate) struct UserRow {
    pub id: Uuid,
    pub email: String,
    pub google_sub: Option<String>,
    pub handle: String,
    pub display_name: String,
    pub avatar_url: Option<String>,
    pub timezone: String,
    pub role: String,
    pub status: String,
    pub is_system: bool,
    pub created_at: Timestamp,
    pub last_login_at: Option<Timestamp>,
}

impl TryFrom<UserRow> for User {
    type Error = IdentityError;

    fn try_from(r: UserRow) -> Result<Self, IdentityError> {
        Ok(User {
            id: UserId::from_uuid(r.id),
            email: r.email,
            google_sub: r.google_sub,
            handle: r.handle,
            display_name: r.display_name,
            avatar_url: r.avatar_url,
            timezone: r.timezone,
            role: r
                .role
                .parse::<Role>()
                .map_err(|_| IdentityError::Internal("unknown role in the database"))?,
            status: r.status.parse::<UserStatus>()?,
            is_system: r.is_system,
            created_at: r.created_at,
            last_login_at: r.last_login_at,
        })
    }
}

/// Loads a user by id inside `tx`, locking the row (`FOR NO KEY UPDATE`: serialises writers but not
/// the `FOR KEY SHARE` of foreign-key checks, so reciprocal admin actions cannot deadlock).
pub(crate) async fn load_user(
    tx: &mut Tx,
    id: UserId,
    lock: bool,
) -> Result<Option<User>, IdentityError> {
    let row = if lock {
        query_as!(
            UserRow,
            r#"SELECT id, email, google_sub, handle, display_name, avatar_url, timezone, role, status,
                      is_system, created_at, last_login_at
               FROM identity."user" WHERE id = $1 FOR NO KEY UPDATE"#,
            id.as_uuid()
        )
        .fetch_optional(&mut **tx)
        .await?
    } else {
        query_as!(
            UserRow,
            r#"SELECT id, email, google_sub, handle, display_name, avatar_url, timezone, role, status,
                      is_system, created_at, last_login_at
               FROM identity."user" WHERE id = $1"#,
            id.as_uuid()
        )
        .fetch_optional(&mut **tx)
        .await?
    };
    row.map(User::try_from).transpose()
}

/// The position of a user in the admin list: the keyset the list is ordered and continued by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserKey {
    /// The user's creation time.
    pub created_at: Timestamp,
    /// The user's id (breaks ties between equal creation times).
    pub id: UserId,
}

/// A page of [`Identity::list_users`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserPage {
    /// The users, ordered by `created_at` then `id`.
    pub users: Vec<User>,
    /// The key to continue after, when more users follow.
    pub next: Option<UserKey>,
}

/// The most users one page holds.
pub const USER_PAGE_MAX: u32 = 200;

impl Identity {
    /// The users an admin manages: every user of every status except the system user, ordered by
    /// `created_at` then `id`, `limit` (1 to 200) at a time, after `after` when given.
    ///
    /// # Errors
    /// [`IdentityError::Authz`] when the caller is not an admin, [`IdentityError::Invalid`] for a
    /// limit outside 1 to 200, or a database failure.
    #[tracing::instrument(skip_all, fields(limit))]
    pub async fn list_users(
        &self,
        cx: &Ctx,
        after: Option<UserKey>,
        limit: u32,
    ) -> Result<UserPage, IdentityError> {
        require_admin(cx.principal())?;
        if !(1..=USER_PAGE_MAX).contains(&limit) {
            return Err(IdentityError::Invalid("limit must be 1 to 200"));
        }
        let (after_at, after_id) =
            after.map_or((None, None), |k| (Some(k.created_at), Some(k.id.as_uuid())));
        let mut tx = Tx::begin(self.lookup_db(), SCHEMA, cx).await?;
        let rows = query_as!(
            UserRow,
            r#"SELECT id, email, google_sub, handle, display_name, avatar_url, timezone, role, status,
                      is_system, created_at, last_login_at
               FROM identity."user"
               WHERE NOT is_system
                 AND ($1::timestamptz IS NULL OR (created_at, id) > ($1, $2::uuid))
               ORDER BY created_at, id
               LIMIT $3"#,
            after_at as Option<Timestamp>,
            after_id as Option<Uuid>,
            i64::from(limit) + 1
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        let mut users = rows
            .into_iter()
            .map(User::try_from)
            .collect::<Result<Vec<_>, _>>()?;
        let more = users.len() > limit as usize;
        users.truncate(limit as usize);
        let next = if more {
            users.last().map(|u| UserKey {
                created_at: u.created_at,
                id: u.id,
            })
        } else {
            None
        };
        Ok(UserPage { users, next })
    }

    /// The user with `id`, if there is one.
    ///
    /// # Errors
    /// A database failure.
    #[tracing::instrument(skip_all, fields(user_id = %id))]
    pub async fn user(&self, id: UserId) -> Result<Option<User>, IdentityError> {
        let cx = self.system_cx();
        let mut tx = Tx::begin(self.lookup_db(), SCHEMA, &cx).await?;
        let user = load_user(&mut tx, id, false).await?;
        tx.rollback().await?;
        Ok(user)
    }

    /// The user whose email is `email` (compared lowercase and trimmed), of any status, system
    /// user included. For the privacy resolver (ADR-0019).
    ///
    /// # Errors
    /// A database failure.
    #[tracing::instrument(skip_all)]
    pub async fn user_by_email(&self, email: &str) -> Result<Option<User>, IdentityError> {
        let email = email.trim().to_lowercase();
        let cx = self.system_cx();
        let mut tx = Tx::begin(self.lookup_db(), SCHEMA, &cx).await?;
        let row = select_by_email(&mut tx, &email).await?;
        tx.rollback().await?;
        row.map(User::try_from).transpose()
    }

    /// The active, non-system users whose handles are `handles`, keyed by the input string as
    /// given. Each handle is written with or without its `@` and compared case-insensitively
    /// (`@maya`, `maya` and `@MAYA` name the same user). Unknown, inactive and system users and
    /// malformed handles are absent. For resolving `@mentions` in Markdown.
    ///
    /// # Errors
    /// A database failure.
    #[tracing::instrument(skip_all, fields(handles = handles.len()))]
    pub async fn users_by_handle(
        &self,
        handles: &[&str],
    ) -> Result<HashMap<String, UserId>, IdentityError> {
        let normalised: Vec<(&str, String)> = handles
            .iter()
            .map(|h| {
                let bare = h.trim().trim_start_matches('@').to_lowercase();
                (*h, format!("@{bare}"))
            })
            .filter(|(_, n)| valid_handle(n))
            .collect();
        if normalised.is_empty() {
            return Ok(HashMap::new());
        }
        let wanted: Vec<String> = normalised.iter().map(|(_, n)| n.clone()).collect();
        let cx = self.system_cx();
        let mut tx = Tx::begin(self.lookup_db(), SCHEMA, &cx).await?;
        let rows: Vec<(Uuid, String)> = sqlx::query_as(
            r#"SELECT id, handle FROM identity."user"
               WHERE handle = ANY($1) AND status = 'active' AND NOT is_system"#,
        )
        .bind(wanted)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        let by_handle: HashMap<String, UserId> = rows
            .into_iter()
            .map(|(id, handle)| (handle, UserId::from_uuid(id)))
            .collect();
        Ok(normalised
            .into_iter()
            .filter_map(|(input, n)| by_handle.get(&n).map(|id| (input.to_owned(), *id)))
            .collect())
    }

    /// The active, non-system users whose emails are `emails`, keyed by the trimmed, lower-cased
    /// email. Blank inputs, unknown addresses and inactive or system users are absent. For
    /// matching meeting participants to people.
    ///
    /// # Errors
    /// A database failure.
    #[tracing::instrument(skip_all, fields(emails = emails.len()))]
    pub async fn users_by_email(
        &self,
        emails: &[String],
    ) -> Result<HashMap<String, UserId>, IdentityError> {
        let mut wanted: Vec<String> = emails
            .iter()
            .map(|e| e.trim().to_lowercase())
            .filter(|e| !e.is_empty())
            .collect();
        wanted.sort();
        wanted.dedup();
        if wanted.is_empty() {
            return Ok(HashMap::new());
        }
        let cx = self.system_cx();
        let mut tx = Tx::begin(self.lookup_db(), SCHEMA, &cx).await?;
        let rows: Vec<(Uuid, String)> = sqlx::query_as(
            r#"SELECT id, email FROM identity."user"
               WHERE email = ANY($1) AND status = 'active' AND NOT is_system"#,
        )
        .bind(wanted)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(rows
            .into_iter()
            .map(|(id, email)| (email, UserId::from_uuid(id)))
            .collect())
    }

    /// Finds or creates the user of a verified Google identity (ADR-0109 §3).
    ///
    /// `invite_hash` is the SHA-256 of the invite token the sign-in carried through the login
    /// state, if any. The user is found by `google_sub`, else by lowercased email (a row an admin
    /// or a seed created), which links the subject unless the row already holds another one.
    /// A found user keeps their role; the `hd` must be a configured workspace domain only for an
    /// `admin` or `member`, a `guest` needs none. A bootstrap admin who is not an admin is
    /// promoted (never demoted). Suspended, deactivated and system users are refused.
    /// `last_login_at` is set.
    ///
    /// A person with **no user** is created only through an invite or as a bootstrap admin:
    /// without an invite hash the sign-in is [`Refusal::NotInvited`]; a hash that names no
    /// invite, or a used, revoked or expired one, is refused in that order; the verified email
    /// must equal the invite's ([`Refusal::WrongAccount`], nothing consumed); a `member` or `admin`
    /// invite also needs a workspace `hd`. The user gets the invite's role and `invited_by`, is
    /// gated (`onboarded_at` null) unless a guest, and the invite is redeemed in the same
    /// transaction. Bootstrap admins are created onboarded and ignore the invite.
    ///
    /// A person who has a user and arrives with a hash proceeds only when the verified email is the
    /// invite's own; any other account is a [`Refusal::WrongAccount`]. The invite is left alone.
    ///
    /// # Errors
    /// [`IdentityError::SignInRefused`], or a database failure.
    #[tracing::instrument(skip_all, fields(user_id = tracing::field::Empty))]
    pub async fn provision_google(
        &self,
        google: &VerifiedIdentity,
        invite_hash: Option<&[u8]>,
    ) -> Result<User, IdentityError> {
        self.provision_identity(
            &IdentityOrigin::Google { trusted: true },
            google,
            invite_hash,
        )
        .await
    }

    /// [`provision_google`](Self::provision_google) for any origin (OS6b, ADR-0120 section 3).
    ///
    /// A person is found by their subject: `google_sub` for Google, `identity.user_identity` for a
    /// generic provider. Only a **trusted** origin may match an existing account by email (which
    /// then links the subject) and may create or promote a bootstrap admin; an untrusted provider
    /// that arrives with the email of an existing, unlinked account is
    /// [`Refusal::NotLinked`]. The `hd` claim is a Google rule: it is checked only for
    /// [`IdentityOrigin::Google`], and only when `workspace_domains` is not empty (an empty list
    /// means no domain restriction). A new person still needs an invite or a bootstrap address.
    ///
    /// # Errors
    /// [`IdentityError::SignInRefused`], or a database failure.
    #[tracing::instrument(skip_all, fields(user_id = tracing::field::Empty))]
    pub async fn provision_identity(
        &self,
        origin: &IdentityOrigin,
        google: &VerifiedIdentity,
        invite_hash: Option<&[u8]>,
    ) -> Result<User, IdentityError> {
        let email = Self::check_identity_claims(google)?;
        let mut attempt = 1;
        loop {
            match self
                .provision_once(origin, google, &email, invite_hash)
                .await
            {
                Err(e)
                    if (e.is_unique_violation()
                        || matches!(&e, IdentityError::Conflict(LINK_RACE)))
                        && attempt < PROVISION_ATTEMPTS =>
                {
                    attempt += 1;
                }
                result => {
                    match &result {
                        Ok(user) => {
                            tracing::Span::current()
                                .record("user_id", tracing::field::display(user.id));
                        }
                        Err(IdentityError::SignInRefused(refusal))
                            if refusal.is_invite_family() || refusal.is_signup() =>
                        {
                            self.audit_refusal(&email, refusal).await;
                        }
                        Err(_) => {}
                    }
                    return result;
                }
            }
        }
    }

    /// The claims every sign-in needs, whatever the person: a verified, well-formed email.
    /// Returns the normalized address.
    fn check_identity_claims(verified: &VerifiedIdentity) -> Result<String, IdentityError> {
        if !verified.email_verified {
            return Err(IdentityError::SignInRefused(Refusal::EmailNotVerified));
        }
        let email = verified.email.trim().to_lowercase();
        if !email.contains('@') {
            return Err(IdentityError::Invalid("the email address is not valid"));
        }
        Ok(email)
    }

    /// Whether `verified` could sign `role` in through `origin` (OS6g-2): the same claim and
    /// domain rules as [`provision_identity`](Self::provision_identity) (a verified email, and for
    /// a member or admin on Google the `hd` rule), without needing the email to match anyone. A
    /// link must pass it, so a person never holds an identity that could not sign in.
    ///
    /// # Errors
    /// [`IdentityError::SignInRefused`] or [`IdentityError::Invalid`].
    pub(crate) fn check_link_eligible(
        &self,
        origin: &IdentityOrigin,
        verified: &VerifiedIdentity,
        role: Role,
    ) -> Result<(), IdentityError> {
        Self::check_identity_claims(verified)?;
        if matches!(role, Role::Admin | Role::Member) && !self.domain_ok(origin, verified) {
            return Err(IdentityError::SignInRefused(Refusal::WrongDomain));
        }
        Ok(())
    }

    /// Records a refused invite sign-in with the address's hash (never the address). A failure to
    /// record is logged: the refusal itself stands.
    async fn audit_refusal(&self, email: &str, refusal: &Refusal) {
        let cx = self.system_cx();
        let event = IdentityEvent::SignInRefused {
            email_sha256: crate::invites::email_sha256_hex(email),
            reason: refusal.code().to_owned(),
        };
        let result = async {
            let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
            self.sink().record(&mut tx, event).await?;
            tx.commit().await?;
            Ok::<(), IdentityError>(())
        }
        .await;
        if let Err(e) = result {
            tracing::warn!(code = ?wrapt_core::HasErrorCode::error_code(&e), "identity: a refused sign-in could not be audited");
        }
    }

    /// The domain rule (ADR-0109 section 3 step 4a, ADR-0120 section 3): Google's `hd` must be a
    /// workspace domain, unless the list is empty (no restriction). A generic provider has no
    /// `hd`; its accounts are admitted by invite, link or bootstrap alone.
    fn domain_ok(&self, origin: &IdentityOrigin, verified: &VerifiedIdentity) -> bool {
        if !matches!(origin, IdentityOrigin::Google { .. }) {
            return true;
        }
        let domains = &self.config().workspace_domains;
        domains.is_empty()
            || verified.hd.as_deref().is_some_and(|hd| {
                let hd = hd.trim().to_lowercase();
                domains.contains(&hd)
            })
    }

    /// What the sign-up mode makes of a person with no user and no invite (OS6d, plan decision 6).
    /// An untrusted origin never admits by domain nor files a request.
    async fn signup_decision(
        &self,
        tx: &mut Tx,
        trusted: bool,
        email: &str,
        now: Timestamp,
    ) -> Result<SignupDecision, IdentityError> {
        let policy = crate::signup::load_policy(tx, false).await?;
        Ok(match policy.mode {
            SignupMode::Invite => SignupDecision::Refuse(Refusal::NotInvited),
            SignupMode::Closed => SignupDecision::Refuse(Refusal::SignupClosed),
            SignupMode::Domain if trusted && policy.admits_domain_of(email) => {
                SignupDecision::Create(policy.domain_role)
            }
            SignupMode::Domain => SignupDecision::Refuse(Refusal::NotInvited),
            SignupMode::Approval if !trusted => SignupDecision::Refuse(Refusal::NotInvited),
            SignupMode::Approval => {
                match crate::signup::admission(tx, now, Admit::Oidc { email }).await? {
                    Admission::Filed(request_id) => {
                        self.sink()
                            .record(
                                tx,
                                IdentityEvent::SignupRequested {
                                    request_id,
                                    source: "oidc",
                                    email_sha256: crate::invites::email_sha256_hex(email),
                                },
                            )
                            .await?;
                        SignupDecision::FileAndRefuse(Refusal::SignupPending)
                    }
                    // A denied person stays quietly refused: the same page as a waiting one.
                    Admission::Existing(_) | Admission::Denied => {
                        SignupDecision::Refuse(Refusal::SignupPending)
                    }
                    Admission::Full => SignupDecision::Refuse(Refusal::SignupClosed),
                }
            }
        })
    }

    /// Creates the user of `new` in `tx` (the one place a user row is made: the OIDC and invite
    /// path of [`provision_identity`](Self::provision_identity), the emailed sign-up and an
    /// approval all go through it). Takes the identity lock, picks a free handle, inserts the row
    /// as `active`, sets `onboarded_at` (null while `gated`) and `invited_by`, and tells the
    /// projects provider. `None` when a user with the address already exists (nothing changed).
    /// Records no event: the caller does.
    async fn insert_user_row(
        &self,
        tx: &mut Tx,
        new: &NewUser<'_>,
        now: Timestamp,
    ) -> Result<Option<UserRow>, IdentityError> {
        // A new admin: the instance row first (plan D12), so a setup redemption or a CLI create
        // racing this sign-in sees it; its tokens are burned by the caller.
        if new.role == Role::Admin {
            sqlx::query("SELECT 1 FROM identity.instance WHERE id FOR UPDATE")
                .fetch_optional(&mut **tx)
                .await?;
        }
        // New users are rare; one at a time keeps handle numbering free of races.
        crate::locks::lock(tx).await?;
        let email = new.email;
        let handle = free_handle(tx, email).await?;
        let display_name = display_name(new.name, email);
        let inserted = query_as!(
            UserRow,
            r#"INSERT INTO identity."user"
                       (id, email, google_sub, handle, display_name, avatar_url, role, status,
                        created_at, updated_at)
                   VALUES ($1, $2, $3, $4, $5, $6, $7, 'active', $8, $8)
                   ON CONFLICT (email) DO NOTHING
                   RETURNING id, email, google_sub, handle, display_name, avatar_url, timezone, role,
                             status, is_system, created_at, last_login_at"#,
            UserId::new().as_uuid(),
            email,
            new.google_sub,
            handle,
            display_name,
            new.picture,
            new.role.as_str(),
            now
        )
        .fetch_optional(&mut **tx)
        .await?;
        let Some(row) = inserted else {
            return Ok(None);
        };
        // Members and admins who come through an invite are gated until the checklist is done;
        // guests and bootstrap admins are never gated (ADR-0109).
        let onboarded_at = (!new.gated).then_some(now);
        sqlx::query(
            r#"UPDATE identity."user" SET onboarded_at = $2, invited_by = $3 WHERE id = $1"#,
        )
        .bind(row.id)
        .bind(onboarded_at)
        .bind(new.invited_by.map(|u| u.as_uuid()))
        .execute(&mut **tx)
        .await?;
        // Project membership of the new user, in the same transaction: an error rolls the
        // creation back (ADR-0112). Which projects an invite names is Onboarding's follow-up;
        // until then the list is empty.
        if let Some(provider) = self.projects_provider() {
            provider
                .on_user_created(tx, UserId::from_uuid(row.id), &[])
                .await?;
        }
        Ok(Some(row))
    }

    /// [`insert_user_row`](Self::insert_user_row) for the sign-up paths that are not a provider
    /// sign-in: returns the new user, or `None` when the address is taken.
    pub(crate) async fn create_user_in_tx(
        &self,
        tx: &mut Tx,
        new: &NewUser<'_>,
        now: Timestamp,
    ) -> Result<Option<User>, IdentityError> {
        self.insert_user_row(tx, new, now)
            .await?
            .map(User::try_from)
            .transpose()
    }

    async fn provision_once(
        &self,
        origin: &IdentityOrigin,
        google: &VerifiedIdentity,
        email: &str,
        invite_hash: Option<&[u8]>,
    ) -> Result<User, IdentityError> {
        let cx = self.system_cx();
        let now = cx.now();
        let trusted = match origin {
            IdentityOrigin::Google { trusted } | IdentityOrigin::Oidc { trusted, .. } => *trusted,
        };
        // A lax identity provider must not mint admins: bootstrap needs a trusted origin.
        let bootstrap = trusted
            && self
                .config()
                .bootstrap_admins
                .iter()
                .any(|a| a.trim().to_lowercase() == email);
        // Google's subject lives in `user.google_sub`; every other subject in `user_identity`.
        let google_sub = match origin {
            IdentityOrigin::Google { .. } => Some(google.sub.as_str()),
            IdentityOrigin::Oidc { .. } => None,
        };
        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;

        // A redemption takes the instance row before the invite row (OV1b D8), the order every
        // admission path uses, so the guard below never waits behind an invite lock.
        if invite_hash.is_some() {
            crate::setup::lock_instance(&mut tx).await?;
        }
        // The invite row is locked next, so two sign-ins with one link serialise: the second
        // sees it redeemed.
        let invite = match invite_hash {
            Some(hash) => crate::invites::load_by_hash(&mut tx, hash, true, now).await?,
            None => None,
        };

        let mut existing = match origin {
            IdentityOrigin::Google { .. } => {
                query_as!(
                    UserRow,
                    r#"SELECT id, email, google_sub, handle, display_name, avatar_url, timezone, role, status,
                      is_system, created_at, last_login_at
               FROM identity."user" WHERE google_sub = $1 FOR NO KEY UPDATE"#,
                    google.sub
                )
                .fetch_optional(&mut *tx)
                .await?
            }
            IdentityOrigin::Oidc { provider_id, .. } => {
                let linked: Option<Uuid> = sqlx::query_scalar(
                    "SELECT user_id FROM identity.user_identity WHERE provider_id = $1 AND subject = $2",
                )
                .bind(provider_id)
                .bind(&google.sub)
                .fetch_optional(&mut *tx)
                .await?;
                match linked {
                    Some(user_id) => {
                        sqlx::query_as::<_, UserRow>(
                            r#"SELECT id, email, google_sub, handle, display_name, avatar_url, timezone, role,
                                      status, is_system, created_at, last_login_at
                               FROM identity."user" WHERE id = $1 FOR NO KEY UPDATE"#,
                        )
                        .bind(user_id)
                        .fetch_optional(&mut *tx)
                        .await?
                    }
                    None => None,
                }
            }
        };
        if existing.is_none() {
            existing = select_by_email(&mut tx, email).await?;
            // An untrusted provider cannot vouch for the address: it never matches an account.
            if existing.is_some() && !trusted {
                return Err(IdentityError::SignInRefused(Refusal::NotLinked));
            }
        }

        let mut created = false;
        let mut redeem = None;
        let row = if let Some(row) = existing {
            // A person who already has a user and arrives with a link: only the invite's own
            // person proceeds, and nothing is consumed.
            if invite_hash.is_some() {
                let invite = invite
                    .as_ref()
                    .ok_or(IdentityError::SignInRefused(Refusal::InviteInvalid))?;
                if invite.email != email {
                    return Err(IdentityError::SignInRefused(Refusal::WrongAccount {
                        invited_email: invite.email.clone(),
                    }));
                }
            }
            row
        } else {
            // A new person: not while the owner has no account (OV1b D8). This covers a
            // configured bootstrap admin, an invite redemption and a domain or approval sign-up.
            if crate::setup::lock_local_mode(&mut tx).await?.is_some() {
                return Err(IdentityError::SignInRefused(Refusal::SignupClosed));
            }
            // (role, invited_by, gated) of the new user.
            let (role, invited_by, gated) = if bootstrap {
                if !self.domain_ok(origin, google) {
                    return Err(IdentityError::SignInRefused(Refusal::WrongDomain));
                }
                (Role::Admin, None, false)
            } else if invite_hash.is_none() {
                // No user, no invite, not a bootstrap admin: the sign-up mode decides (OS6d).
                match self.signup_decision(&mut tx, trusted, email, now).await? {
                    SignupDecision::Create(role) => {
                        // Gated like an invited person unless no first-run step is required.
                        let gated = role != Role::Guest && self.any_step_required().await;
                        (role, None, gated)
                    }
                    SignupDecision::Refuse(refusal) => {
                        return Err(IdentityError::SignInRefused(refusal));
                    }
                    SignupDecision::FileAndRefuse(refusal) => {
                        // The request was filed in this transaction: keep it, refuse the sign-in.
                        tx.commit().await?;
                        return Err(IdentityError::SignInRefused(refusal));
                    }
                }
            } else {
                let invite = invite.ok_or(IdentityError::SignInRefused(Refusal::InviteInvalid))?;
                crate::invites::check_redeemable(&invite).map_err(|r| {
                    IdentityError::SignInRefused(match r {
                        InviteRefusal::Unknown => Refusal::InviteInvalid,
                        InviteRefusal::Used => Refusal::InviteUsed,
                        InviteRefusal::Revoked => Refusal::InviteRevoked,
                        InviteRefusal::Expired => Refusal::InviteExpired,
                    })
                })?;
                let wrong_account = || {
                    IdentityError::SignInRefused(Refusal::WrongAccount {
                        invited_email: invite.email.clone(),
                    })
                };
                if invite.email != email {
                    return Err(wrong_account());
                }
                if matches!(invite.role, Role::Admin | Role::Member)
                    && !self.domain_ok(origin, google)
                {
                    return Err(wrong_account());
                }
                // A member or admin is gated unless no first-run step is required (OS6e):
                // unbound or failing means required, today's behaviour.
                let gated = invite.role != Role::Guest && self.any_step_required().await;
                let result = (invite.role, Some(invite.invited_by), gated);
                redeem = Some(invite);
                result
            };
            let new_user = NewUser {
                email,
                google_sub,
                name: google.name.as_deref(),
                picture: google.picture.as_deref(),
                role,
                invited_by,
                gated,
            };
            match self.insert_user_row(&mut tx, &new_user, now).await? {
                Some(row) => {
                    created = true;
                    row
                }
                // Another sign-in created the user between our read and our insert.
                None => {
                    redeem = None;
                    select_by_email(&mut tx, email)
                        .await?
                        .ok_or(IdentityError::Internal(
                            "the user vanished during provisioning",
                        ))?
                }
            }
        };

        if row.is_system {
            return Err(IdentityError::SignInRefused(Refusal::SystemUser));
        }
        if let IdentityOrigin::Oidc { provider_id, .. } = origin {
            // One subject per person at a provider: the same person with another subject is refused.
            let other: Option<String> = sqlx::query_scalar(
                "SELECT subject FROM identity.user_identity WHERE provider_id = $1 AND user_id = $2",
            )
            .bind(provider_id)
            .bind(row.id)
            .fetch_optional(&mut *tx)
            .await?;
            if other.is_some_and(|s| s != google.sub) {
                return Err(IdentityError::SignInRefused(Refusal::SubjectMismatch));
            }
        } else if row.google_sub.as_deref().is_some_and(|s| s != google.sub) {
            return Err(IdentityError::SignInRefused(Refusal::SubjectMismatch));
        }
        match row.status.parse::<UserStatus>()? {
            UserStatus::Active => {}
            UserStatus::Suspended => return Err(IdentityError::SignInRefused(Refusal::Suspended)),
            UserStatus::Deactivated => {
                return Err(IdentityError::SignInRefused(Refusal::Deactivated));
            }
        }

        let old_role = row
            .role
            .parse::<Role>()
            .map_err(|_| IdentityError::Internal("unknown role in the database"))?;
        let new_role = if bootstrap { Role::Admin } else { old_role };
        // Role-aware domain check, after the lookup (ADR-0109 §3 step 4a): a guest needs no `hd`.
        if matches!(new_role, Role::Admin | Role::Member) && !self.domain_ok(origin, google) {
            return Err(IdentityError::SignInRefused(Refusal::WrongDomain));
        }
        let updated = query_as!(
            UserRow,
            r#"UPDATE identity."user"
               SET google_sub = COALESCE(google_sub, $2), role = $3, last_login_at = $4,
                   updated_at = CASE WHEN role <> $3 OR google_sub IS NULL THEN $4 ELSE updated_at END
               WHERE id = $1
               RETURNING id, email, google_sub, handle, display_name, avatar_url, timezone, role,
                         status, is_system, created_at, last_login_at"#,
            row.id,
            google_sub,
            new_role.as_str(),
            now
        )
        .fetch_one(&mut *tx)
        .await?;
        let user = User::try_from(updated)?;
        if let IdentityOrigin::Oidc { provider_id, .. } = origin {
            // Atomic: when a concurrent sign-in linked this subject first, the link's owner
            // is read back; a different owner rolls this attempt back (never a session for a
            // user the subject is not linked to), and the retry finds the link.
            let owner: Uuid = sqlx::query_scalar(
                "INSERT INTO identity.user_identity (provider_id, subject, user_id, created_at, last_login_at)
                 VALUES ($1, $2, $3, $4, $4)
                 ON CONFLICT (provider_id, subject) DO UPDATE SET last_login_at = EXCLUDED.last_login_at
                 RETURNING user_id",
            )
            .bind(provider_id)
            .bind(&google.sub)
            .bind(row.id)
            .bind(now)
            .fetch_one(&mut *tx)
            .await?;
            if owner != row.id {
                return Err(IdentityError::Conflict(LINK_RACE));
            }
        }

        if created {
            if user.role == Role::Admin {
                crate::setup::burn_tokens(&mut tx, now).await?;
            }
            self.sink()
                .record(
                    &mut tx,
                    IdentityEvent::UserProvisioned {
                        user_id: user.id,
                        role: user.role,
                    },
                )
                .await?;
            if let Some(invite) = &redeem {
                self.redeem_in_tx(&mut tx, invite, user.id, now).await?;
            }
        } else if old_role != new_role {
            self.sink()
                .record(
                    &mut tx,
                    IdentityEvent::UserRoleChanged {
                        user_id: user.id,
                        from: old_role,
                        to: new_role,
                        by: SYSTEM_USER_ID,
                    },
                )
                .await?;
        }
        tx.commit().await?;
        if old_role != new_role {
            self.evict_user(user.id);
        }
        Ok(user)
    }

    /// Creates or updates users with explicit ids (fixtures and tests).
    /// Idempotent: a seed that exists is brought to the given email, handle, name and role and
    /// set `active`. The system user cannot be seeded.
    ///
    /// # Errors
    /// [`IdentityError::Invalid`] for a malformed email or handle,
    /// [`IdentityError::Conflict`] when the system user's id is given, or a database failure
    /// (including a unique violation when another user holds the email or handle).
    #[tracing::instrument(skip_all, fields(count = seeds.len()))]
    pub async fn seed_users(&self, seeds: &[SeedUser<'_>]) -> Result<(), IdentityError> {
        for seed in seeds {
            if seed.email != seed.email.to_lowercase() || !seed.email.contains('@') {
                return Err(IdentityError::Invalid(
                    "a seed email must be a lowercase address",
                ));
            }
            if !valid_handle(seed.handle) || seed.handle.ends_with(['.', '_', '-']) {
                return Err(IdentityError::Invalid("a seed handle is not valid"));
            }
        }
        let cx = self.system_cx();
        let now = cx.now();
        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        for seed in seeds {
            let inserted = query_scalar!(
                r#"INSERT INTO identity."user"
                       (id, email, handle, display_name, role, status, created_at, updated_at)
                   VALUES ($1, $2, $3, $4, $5, 'active', $6, $6)
                   ON CONFLICT (id) DO UPDATE
                   SET email = EXCLUDED.email, handle = EXCLUDED.handle,
                       display_name = EXCLUDED.display_name, role = EXCLUDED.role,
                       status = 'active', updated_at = EXCLUDED.updated_at
                   WHERE NOT identity."user".is_system
                   RETURNING (xmax = 0) AS "inserted!""#,
                seed.id.as_uuid(),
                seed.email,
                seed.handle,
                seed.display_name,
                seed.role.as_str(),
                now
            )
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(IdentityError::Conflict("the system user cannot be changed"))?;
            if inserted {
                // Seeded users (fixtures, tests) are created onboarded
                // (ADR-0109). A seed that exists keeps its state, so a test can gate it.
                sqlx::query(r#"UPDATE identity."user" SET onboarded_at = $2 WHERE id = $1"#)
                    .bind(seed.id.as_uuid())
                    .bind(now)
                    .execute(&mut *tx)
                    .await?;
                if let Some(provider) = self.projects_provider() {
                    provider.on_user_created(&mut tx, seed.id, &[]).await?;
                }
                self.sink()
                    .record(
                        &mut tx,
                        IdentityEvent::UserProvisioned {
                            user_id: seed.id,
                            role: seed.role,
                        },
                    )
                    .await?;
            }
        }
        // A seeded admin completes a pending instance, so a development or test database is
        // never in setup (OS6c D11).
        if seeds.iter().any(|s| s.role == Role::Admin)
            && crate::setup::mark_complete(&mut tx, now, None).await?
        {
            crate::setup::burn_tokens(&mut tx, now).await?;
            self.sink()
                .record(
                    &mut tx,
                    IdentityEvent::InstanceSetupCompleted {
                        by: None,
                        via: "seed",
                    },
                )
                .await?;
        }
        tx.commit().await?;
        for seed in seeds {
            self.evict_user(seed.id);
        }
        Ok(())
    }
}

/// What a new user row is made from.
pub(crate) struct NewUser<'a> {
    pub(crate) email: &'a str,
    pub(crate) google_sub: Option<&'a str>,
    pub(crate) name: Option<&'a str>,
    pub(crate) picture: Option<&'a str>,
    pub(crate) role: Role,
    pub(crate) invited_by: Option<UserId>,
    /// Whether the person must finish the first-run checklist (`onboarded_at` stays null).
    pub(crate) gated: bool,
}

async fn select_by_email(tx: &mut Tx, email: &str) -> Result<Option<UserRow>, IdentityError> {
    Ok(query_as!(
        UserRow,
        r#"SELECT id, email, google_sub, handle, display_name, avatar_url, timezone, role, status,
                  is_system, created_at, last_login_at
           FROM identity."user" WHERE email = $1 FOR NO KEY UPDATE"#,
        email
    )
    .fetch_optional(&mut **tx)
    .await?)
}

/// The first handle derived from `email` that no user holds.
pub(crate) async fn free_handle(tx: &mut Tx, email: &str) -> Result<String, IdentityError> {
    let base = handle_base(email);
    for n in 1..=10_000_u32 {
        let candidate = handle_candidate(&base, n);
        let taken = query_scalar!(
            r#"SELECT EXISTS (SELECT 1 FROM identity."user" WHERE handle = $1) AS "taken!""#,
            candidate
        )
        .fetch_one(&mut **tx)
        .await?;
        if !taken {
            return Ok(candidate);
        }
    }
    Err(IdentityError::Internal("no free handle"))
}

/// The email's local part reduced to `[a-z0-9._-]`, starting and ending with a letter or digit.
fn handle_base(email: &str) -> String {
    let local = email.split('@').next().unwrap_or_default();
    let kept: String = local
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
        .collect();
    let trimmed = kept
        .trim_start_matches(|c: char| !c.is_ascii_alphanumeric())
        .trim_end_matches(['.', '_', '-']);
    if trimmed.is_empty() {
        "user".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// `@base` for `n = 1`, `@base-2`, `@base-3`, ... otherwise, cut to the handle length limit.
fn handle_candidate(base: &str, n: u32) -> String {
    let suffix = if n == 1 {
        String::new()
    } else {
        format!("-{n}")
    };
    let keep = HANDLE_MAX - suffix.len();
    let base: String = base.chars().take(keep).collect();
    let base = base.trim_end_matches(['.', '_', '-']);
    format!("@{base}{suffix}")
}

pub(crate) fn display_name(name: Option<&str>, email: &str) -> String {
    name.map(str::trim).filter(|n| !n.is_empty()).map_or_else(
        || email.split('@').next().unwrap_or("user").to_owned(),
        ToOwned::to_owned,
    )
}

/// The database's handle check: `@`, a letter or digit, then up to 38 of `[a-z0-9._-]`.
pub(crate) fn valid_handle(handle: &str) -> bool {
    let Some(rest) = handle.strip_prefix('@') else {
        return false;
    };
    let mut chars = rest.chars();
    let first_ok = chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    first_ok
        && rest.chars().count() <= HANDLE_MAX
        && chars
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_derive_from_the_local_part() {
        assert_eq!(handle_base("maya.lind@wrapt.example"), "maya.lind");
        assert_eq!(handle_base("maya+tag@wrapt.example"), "mayatag");
        assert_eq!(handle_base("_.-x@wrapt.example"), "x");
        assert_eq!(handle_base("+++@wrapt.example"), "user");
        assert_eq!(handle_base("müller@wrapt.example"), "mller");
        assert_eq!(handle_base("tom_@wrapt.example"), "tom");
        assert_eq!(handle_base("a.b-@wrapt.example"), "a.b");
        assert_eq!(handle_base("___@wrapt.example"), "user");
        assert_eq!(handle_base("._tom._-+@wrapt.example"), "tom");
    }

    #[test]
    fn candidates_get_suffixes_and_stay_within_the_limit() {
        assert_eq!(handle_candidate("maya", 1), "@maya");
        assert_eq!(handle_candidate("maya", 2), "@maya-2");
        assert_eq!(handle_candidate("maya", 13), "@maya-13");
        let long = "a".repeat(60);
        assert_eq!(handle_candidate(&long, 1).len(), 40);
        assert_eq!(
            handle_candidate(&long, 12),
            format!("@{}-12", "a".repeat(36))
        );
        assert!(valid_handle(&handle_candidate(&long, 12)));
    }

    #[test]
    fn candidates_trim_punctuation_at_the_cut_before_suffixing() {
        let local = format!("{}.aa.{}", "a".repeat(35), "z".repeat(21));
        assert_eq!(local.len(), 60);
        let base = handle_base(&format!("{local}@wrapt.example"));
        assert_eq!(
            handle_candidate(&base, 1),
            format!("@{}.aa", "a".repeat(35))
        );
        assert_eq!(
            handle_candidate(&base, 12),
            format!("@{}-12", "a".repeat(35))
        );
    }

    #[test]
    fn generated_handles_are_valid_and_end_in_a_letter_or_digit() {
        let alphabet = b"abcxyz019._-+!ABC";
        let mut state = 7_u64;
        for i in 0..1_000 {
            let mut local = String::new();
            for _ in 0..i % 81 {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1);
                let index =
                    usize::try_from(state % u64::try_from(alphabet.len()).unwrap()).unwrap();
                local.push(char::from(alphabet[index]));
            }
            let base = handle_base(&format!("{local}@wrapt.example"));
            for n in [1, 2, 12, 10_000] {
                let handle = handle_candidate(&base, n);
                assert!(valid_handle(&handle), "{handle}");
                assert!(
                    handle.ends_with(|c: char| c.is_ascii_alphanumeric()),
                    "{handle}"
                );
                let bare_base = handle.trim_start_matches('@');
                let before_suffix = if n == 1 {
                    bare_base
                } else {
                    bare_base.strip_suffix(&format!("-{n}")).unwrap()
                };
                assert!(
                    before_suffix.ends_with(|c: char| c.is_ascii_alphanumeric()),
                    "{handle}"
                );
            }
        }
    }

    #[test]
    fn handle_shape_matches_the_database_check() {
        for ok in [
            "@maya",
            "@a",
            "@0x",
            "@a.b_c-d",
            &format!("@{}", "a".repeat(39)),
        ] {
            assert!(valid_handle(ok), "{ok}");
        }
        for bad in [
            "maya",
            "@",
            "@-a",
            "@.a",
            "@Maya",
            "@a b",
            &format!("@{}", "a".repeat(40)),
        ] {
            assert!(!valid_handle(bad), "{bad}");
        }
    }

    #[test]
    fn display_names_fall_back_to_the_local_part() {
        assert_eq!(
            display_name(Some(" Maya Lind "), "maya@wrapt.example"),
            "Maya Lind"
        );
        assert_eq!(display_name(Some("  "), "maya@wrapt.example"), "maya");
        assert_eq!(display_name(None, "maya@wrapt.example"), "maya");
    }
}
