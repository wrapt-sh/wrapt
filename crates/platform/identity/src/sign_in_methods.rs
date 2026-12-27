//! A person's sign-in methods (OS6g-2, ADR-0120 sections 3 and 5): which ways in they have (the
//! password, linked provider identities), unlinking one under step-up and linking one through a
//! browser round trip ([`crate::web`]'s `link` module owns the redirect and the callback).
//!
//! The rules are in one place:
//!
//! * a **usable** method is the password only when password sign-in is on and a credential exists,
//!   each identity whose provider is enabled (Google through `user.google_sub`), and the email
//!   link (OS6i) for everyone while its row is on and mail is available, and a registered
//!   passkey (OS6h) while the passkey method is on;
//! * an unlink that would leave the person none is `409 last_sign_in_method`; the check and the
//!   change run in one transaction under a per-person advisory lock, so two simultaneous unlinks
//!   cannot both pass;
//! * Google has the synthetic stable id `google` (a fixed string); every other identity has the
//!   uuid of its `user_identity.id`. The provider's subject is never returned.

use sqlx::{query, query_scalar};
use uuid::Uuid;
use wrapt_authz::require_step_up;
use wrapt_core::Ctx;
use wrapt_core::principal::PrincipalKind;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;

use crate::events::IdentityEvent;
use crate::providers::{AuthProvider, Preset, ProviderKind};
use crate::{Identity, IdentityError, SCHEMA};

/// The id of the Google row in the list and in `DELETE /me/sign-in-methods/{id}`.
pub const GOOGLE_METHOD_ID: &str = "google";

/// Whether the person has a password and whether password sign-in is on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasswordMethod {
    /// A credential exists.
    pub set: bool,
    /// Password sign-in is on for the instance.
    pub enabled: bool,
    /// When the password was set.
    pub changed_at: Option<Timestamp>,
}

/// A provider identity linked to the person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkedIdentity {
    /// `google`, or the uuid of the `user_identity` row.
    pub id: String,
    /// The provider's display name.
    pub provider_name: String,
    /// The built-in shape of the provider, if any.
    pub preset: Option<Preset>,
    /// When it was linked.
    pub linked_at: Timestamp,
    /// The last sign-in through it.
    pub last_login_at: Option<Timestamp>,
}

/// An enabled provider the person has not linked yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkableProvider {
    /// The slug to start a link with (`google` for the Google preset).
    pub slug: String,
    /// The provider's display name.
    pub display_name: String,
    /// The built-in shape of the provider, if any.
    pub preset: Option<Preset>,
}

/// `GET /me/sign-in-methods`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MethodsView {
    /// The password.
    pub password: PasswordMethod,
    /// The linked identities.
    pub identities: Vec<LinkedIdentity>,
    /// The enabled providers the person may still link.
    pub linkable: Vec<LinkableProvider>,
}

/// What a started link gives the browser.
#[derive(Debug, Clone)]
pub struct LinkStart {
    /// The provider's authorization URL, with the state: the browser navigates to it.
    pub start_url: String,
    /// The `Set-Cookie` value of the one-time binding cookie.
    pub set_cookie: String,
}

/// The sign-in methods service.
#[derive(Debug, Clone, Copy)]
pub struct SignInMethods<'a> {
    identity: &'a Identity,
}

impl Identity {
    /// The caller's sign-in methods: list, unlink and the start of a link.
    #[must_use]
    pub fn sign_in_methods(&self) -> SignInMethods<'_> {
        SignInMethods { identity: self }
    }
}

/// Serialises the changes of one person's methods (unlink, link) until the transaction ends.
pub(crate) async fn lock_person(tx: &mut Tx, user: Uuid) -> Result<(), IdentityError> {
    query_scalar::<_, ()>("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("identity.sign_in_methods:{user}"))
        .fetch_one(&mut **tx)
        .await?;
    Ok(())
}

/// Serialises changes of the instance's providers (the last way in) until the transaction ends.
pub(crate) async fn lock_instance(tx: &mut Tx) -> Result<(), IdentityError> {
    query_scalar::<_, ()>("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind("identity.sign_in_instance")
        .fetch_one(&mut **tx)
        .await?;
    Ok(())
}

fn require_session(cx: &Ctx) -> Result<(), IdentityError> {
    if cx.principal().kind == PrincipalKind::Session {
        Ok(())
    } else {
        Err(IdentityError::Forbidden(
            "sign-in methods are managed from a browser session",
        ))
    }
}

/// One linked identity row with its provider.
#[derive(sqlx::FromRow)]
pub(crate) struct IdRow {
    pub(crate) id: Option<Uuid>,
    pub(crate) provider_id: Uuid,
    pub(crate) display_name: String,
    pub(crate) slug: String,
    preset: Option<String>,
    created_at: Timestamp,
    last_login_at: Option<Timestamp>,
}

/// What the database holds about a person's ways in.
pub(crate) struct Snapshot {
    pub(crate) password_set: bool,
    password_changed_at: Option<Timestamp>,
    pub(crate) google_sub: Option<String>,
    google_linked_at: Option<Timestamp>,
    created_at: Timestamp,
    google_last_login: Option<Timestamp>,
    /// How many passkeys (OS6h) the person has registered.
    pub(crate) passkeys: i64,
    pub(crate) rows: Vec<IdRow>,
}

pub(crate) async fn snapshot(tx: &mut Tx, user: Uuid) -> Result<Snapshot, IdentityError> {
    let (google_sub, google_linked_at, created_at): (Option<String>, Option<Timestamp>, Timestamp) =
        sqlx::query_as(
            "SELECT google_sub, google_linked_at, created_at FROM identity.\"user\" WHERE id = $1",
        )
        .bind(user)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(IdentityError::NotFound)?;
    let password_changed_at: Option<Timestamp> = query_scalar(
        "SELECT created_at FROM identity.credential WHERE user_id = $1 AND kind = 'password'",
    )
    .bind(user)
    .fetch_optional(&mut **tx)
    .await?;
    let google_last_login: Option<Timestamp> = query_scalar(
        "SELECT max(created_at) FROM identity.session
         WHERE user_id = $1 AND sign_in_method = 'google'",
    )
    .bind(user)
    .fetch_one(&mut **tx)
    .await?;
    let passkeys: i64 = query_scalar("SELECT count(*) FROM identity.passkey WHERE user_id = $1")
        .bind(user)
        .fetch_one(&mut **tx)
        .await?;
    let rows: Vec<IdRow> = sqlx::query_as(
        "SELECT i.id, i.provider_id, p.display_name, p.slug, p.preset, i.created_at, i.last_login_at
         FROM identity.user_identity i JOIN identity.auth_provider p ON p.id = i.provider_id
         WHERE i.user_id = $1 ORDER BY i.created_at, p.slug",
    )
    .bind(user)
    .fetch_all(&mut **tx)
    .await?;
    Ok(Snapshot {
        password_set: password_changed_at.is_some(),
        password_changed_at,
        google_sub,
        google_linked_at,
        created_at,
        google_last_login,
        passkeys,
        rows,
    })
}

/// Which method an unlink removes.
enum Target {
    Google,
    Identity(Uuid),
}

fn google_of(providers: &[AuthProvider]) -> Option<&AuthProvider> {
    providers.iter().find(|p| p.preset == Some(Preset::Google))
}

fn password_enabled(providers: &[AuthProvider], configured: bool) -> bool {
    providers
        .iter()
        .find(|p| p.kind == ProviderKind::Password)
        .map_or(configured, |p| p.enabled)
}

impl Snapshot {
    /// The number of usable methods, leaving out `skip`.
    fn usable(
        &self,
        providers: &[AuthProvider],
        password_on: bool,
        passkey_usable: bool,
        skip: Option<&Target>,
    ) -> usize {
        // The email link (OS6i) is a way in for everyone while it is on and mail is available:
        // `enabled` already includes the notifier, as OS6i's `magic_link_enabled` reads it.
        let magic_on = providers
            .iter()
            .any(|p| p.kind == ProviderKind::MagicLink && p.enabled);
        // A registered passkey (OS6h) is a way in only while the passkey method is usable: the
        // operator flag, a usable relying party and the enabled row (OS6g-4, like
        // `passkey_enabled`); the caller passes that as `passkey_usable`.
        let passkey_on = self.passkeys > 0
            && passkey_usable
            && providers
                .iter()
                .any(|p| p.kind == ProviderKind::Passkey && p.enabled);
        let mut n = usize::from(password_on && self.password_set)
            + usize::from(magic_on)
            + usize::from(passkey_on);
        if self.google_sub.is_some()
            && !matches!(skip, Some(Target::Google))
            && google_of(providers).is_some_and(|p| p.enabled)
        {
            n += 1;
        }
        n + self
            .rows
            .iter()
            .filter(|r| !matches!(skip, Some(Target::Identity(id)) if r.id == Some(*id)))
            .filter(|r| {
                providers
                    .iter()
                    .any(|p| p.id == Some(r.provider_id) && p.enabled)
            })
            .count()
    }
}

impl Identity {
    /// Whether `user` has a way to sign in again on the server's step-up page other than a
    /// passkey (OS6g-4): a password they have set while password sign-in is on, a linked identity
    /// of an enabled provider, or the email link while it is on. The page is built from what the
    /// person can use, not from what the instance has enabled.
    ///
    /// # Errors
    /// [`IdentityError::NotFound`] when the user row does not exist; a database failure.
    pub(crate) async fn has_step_up_alternative(
        &self,
        user: wrapt_core::id::UserId,
        providers: &[AuthProvider],
    ) -> Result<bool, IdentityError> {
        let password_on = password_enabled(providers, self.config().password.enabled);
        let cx = self.system_cx();
        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        let snap = snapshot(&mut tx, user.as_uuid()).await?;
        tx.rollback().await?;
        Ok(snap.usable(providers, password_on, false, None) > 0)
    }
}

impl SignInMethods<'_> {
    /// The caller's password status, linked identities and the providers they may still link.
    ///
    /// # Errors
    /// [`IdentityError::NotFound`] when the caller's user row does not exist; a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn list(&self, cx: &Ctx) -> Result<MethodsView, IdentityError> {
        let identity = self.identity;
        let me = cx.principal().user_id.as_uuid();
        let providers = identity.effective_providers().await?;
        let mut tx = Tx::begin(identity.db(), SCHEMA, cx).await?;
        let snap = snapshot(&mut tx, me).await?;
        tx.rollback().await?;

        let mut identities = Vec::new();
        let google = google_of(&providers);
        if snap.google_sub.is_some() {
            identities.push(LinkedIdentity {
                id: GOOGLE_METHOD_ID.to_owned(),
                provider_name: google
                    .map_or_else(|| "Google".to_owned(), |p| p.display_name.clone()),
                preset: Some(Preset::Google),
                linked_at: snap.google_linked_at.unwrap_or(snap.created_at),
                last_login_at: snap.google_last_login,
            });
        }
        for r in &snap.rows {
            let Some(id) = r.id else { continue };
            identities.push(LinkedIdentity {
                id: id.to_string(),
                provider_name: r.display_name.clone(),
                preset: r
                    .preset
                    .as_deref()
                    .and_then(|p| Preset::from_stored(p).ok()),
                linked_at: r.created_at,
                last_login_at: r.last_login_at,
            });
        }
        identities.sort_by_key(|i| i.linked_at);

        let linkable = providers
            .iter()
            .filter(|p| p.kind == ProviderKind::Oidc && p.enabled)
            .filter(|p| {
                if p.preset == Some(Preset::Google) {
                    snap.google_sub.is_none()
                } else {
                    !snap.rows.iter().any(|r| p.id == Some(r.provider_id))
                }
            })
            .map(|p| LinkableProvider {
                slug: p.slug.clone(),
                display_name: p.display_name.clone(),
                preset: p.preset,
            })
            .collect();
        Ok(MethodsView {
            password: PasswordMethod {
                set: snap.password_set,
                enabled: password_enabled(&providers, identity.config().password.enabled),
                changed_at: snap.password_changed_at,
            },
            identities,
            linkable,
        })
    }

    /// Unlinks the identity `id` (`google`, or a `user_identity` uuid) from the caller. Needs a
    /// browser session with a fresh sign-in. Refused with `Conflict("last_sign_in_method")` when
    /// it is the caller's last usable method; the check and the change share one transaction
    /// under a per-person lock.
    ///
    /// # Errors
    /// [`IdentityError::Forbidden`] for anything but a browser session, `step_up_required`,
    /// [`IdentityError::NotFound`] for an unknown id or another person's, the conflict above, or a
    /// database failure.
    #[tracing::instrument(skip_all)]
    pub async fn unlink(&self, cx: &Ctx, id: &str) -> Result<(), IdentityError> {
        require_session(cx)?;
        require_step_up(cx.principal(), cx.now())?;
        let identity = self.identity;
        let me = cx.principal().user_id;
        let providers = identity.effective_providers().await?;
        let password_on = password_enabled(&providers, identity.config().password.enabled);

        let mut tx = Tx::begin(identity.db(), SCHEMA, cx).await?;
        lock_person(&mut tx, me.as_uuid()).await?;
        let snap = snapshot(&mut tx, me.as_uuid()).await?;
        let (target, slug) = if id == GOOGLE_METHOD_ID {
            snap.google_sub.as_ref().ok_or(IdentityError::NotFound)?;
            (Target::Google, GOOGLE_METHOD_ID.to_owned())
        } else {
            let wanted = Uuid::parse_str(id).map_err(|_| IdentityError::NotFound)?;
            let row = snap
                .rows
                .iter()
                .find(|r| r.id == Some(wanted))
                .ok_or(IdentityError::NotFound)?;
            (Target::Identity(wanted), row.slug.clone())
        };
        // Removing a method that is no way in anyway (its provider is off) takes nothing away.
        let passkey_usable =
            identity.config().passkey.enabled && identity.passkey_relying_party().is_some();
        let counts = snap.usable(&providers, password_on, passkey_usable, None)
            != snap.usable(&providers, password_on, passkey_usable, Some(&target));
        if counts && snap.usable(&providers, password_on, passkey_usable, Some(&target)) == 0 {
            return Err(IdentityError::Conflict("last_sign_in_method"));
        }
        match &target {
            Target::Google => {
                query(
                    "UPDATE identity.\"user\" SET google_sub = NULL, google_linked_at = NULL,
                         updated_at = $2 WHERE id = $1",
                )
                .bind(me.as_uuid())
                .bind(cx.now())
                .execute(&mut *tx)
                .await?;
            }
            Target::Identity(wanted) => {
                query("DELETE FROM identity.user_identity WHERE id = $1 AND user_id = $2")
                    .bind(wanted)
                    .bind(me.as_uuid())
                    .execute(&mut *tx)
                    .await?;
            }
        }
        identity
            .sink()
            .record(
                &mut tx,
                IdentityEvent::SignInMethodUnlinked {
                    user_id: me,
                    provider: slug,
                },
            )
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Starts linking the provider `slug` (`google`, or a provider's slug) to the caller: needs a
    /// browser session with a fresh sign-in, stores a one-time intent bound to `session_id` in
    /// `identity.link_login` and returns the provider's authorization URL and the binding cookie.
    /// The shared callback finishes it (and re-checks the session).
    ///
    /// # Errors
    /// [`IdentityError::Forbidden`] for anything but a browser session or a session that is not
    /// the caller's, `step_up_required`, [`IdentityError::NotFound`] for an unknown, disabled or
    /// password provider, `Conflict("already_linked")`, `ServiceUnavailable` when the provider
    /// cannot be reached, or a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn start_link(
        &self,
        cx: &Ctx,
        session_id: Uuid,
        slug: &str,
    ) -> Result<LinkStart, IdentityError> {
        require_session(cx)?;
        require_step_up(cx.principal(), cx.now())?;
        self.identity.begin_link(cx, session_id, slug).await
    }
}
