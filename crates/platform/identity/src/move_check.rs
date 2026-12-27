//! The sign-in check of a move (OV4f plan D7): who would be locked out at the new
//! address, computed over the **post-restore effective state** of the target.
//!
//! The database rows of the providers move with the bundle; the source's file configuration does
//! not. So a row whose `enabled` is `NULL` resolves against the **target's** configuration, a
//! provider that is file-configured here counts at the target only when the target reports the
//! same issuer and client id, a passkey keeps working only on the same relying-party host, a
//! provider counts only when it passed the test at the new address, the email link never counts
//! (mail at the new address is untested) and local sign-in never does.
//!
//! The identity crate is a platform crate: it takes the target's facts as the plain types here and
//! the app maps the move protocol's messages onto them.

use std::collections::HashSet;

use url::Url;
use uuid::Uuid;
use wrapt_authz::require_admin;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::principal::Role;
use wrapt_db::Tx;

use crate::passkey::rp::RelyingParty;
use crate::providers::{AuthProvider, CredentialSource, Preset, ProviderKind};
use crate::sign_in_methods::snapshot;
use crate::{Identity, IdentityError, SCHEMA};

/// A file-configured sign-in provider the target reports (never a secret).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveTargetProvider {
    /// `google` or `oidc`.
    pub kind: String,
    /// The provider's slug on the target.
    pub slug: String,
    /// The issuer.
    pub issuer: String,
    /// The client id.
    pub client_id: String,
}

/// What the target says about itself: its origin and its configuration-level sign-in settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveTarget {
    /// The target's public origin (`https://wrapt.example`).
    pub origin: String,
    /// `[identity.password] enabled`.
    pub password: bool,
    /// `[identity.passkey] enabled`.
    pub passkey: bool,
    /// `[identity.magic_link]` is on (reported for the page; it never counts).
    pub magic_link: bool,
    /// Its file-configured providers.
    pub file_providers: Vec<MoveTargetProvider>,
}

/// One way a person signs in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MoveMethod {
    /// A password.
    Password,
    /// A registered passkey.
    Passkey,
    /// Google (the Google preset).
    Google,
    /// A linked provider, by slug.
    Provider(String),
    /// The email link (never counts).
    MagicLink,
}

/// How a person gets in at the new address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MoveWayIn {
    /// This method works there unchanged.
    KeepsWorking(MoveMethod),
    /// The target issues a one-time link (password sign-in is on there).
    OneTimeLink,
    /// Nothing works: the move is blocked until this is resolved.
    Blocked,
}

/// One person of the check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovePerson {
    /// The person.
    pub user_id: UserId,
    /// The name shown.
    pub display_name: String,
    /// The email.
    pub email: String,
    /// Admin, member or guest.
    pub role: Role,
    /// The ways in they have now.
    pub current: Vec<MoveMethod>,
    /// What happens to them at the new address.
    pub way_in: MoveWayIn,
}

/// A provider as the check sees it at the target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveProvider {
    /// The registry id (the route `providers/{id}:test` takes it).
    pub id: Uuid,
    /// The slug.
    pub slug: String,
    /// The name shown.
    pub display_name: String,
    /// Its credentials come from the source's file configuration.
    pub file_configured: bool,
    /// It exists in the post-restore effective state and can be tested there.
    pub testable: bool,
    /// It passed the test at the new address in this attempt.
    pub tested: bool,
}

/// The answer of [`Identity::move_sign_in_check`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveSignInCheck {
    /// Every active person who is not the system user: admins first, then by name.
    pub people: Vec<MovePerson>,
    /// Some active admin has a way in that is not `Blocked`.
    pub admin_has_way_in: bool,
    /// Password sign-in is on after the move (so a one-time link works).
    pub password_on_after_move: bool,
    /// The sign-in providers of the post-restore state and whether each was tested.
    pub providers: Vec<MoveProvider>,
}

impl MoveSignInCheck {
    /// The people with no way in.
    #[must_use]
    pub fn blocked(&self) -> Vec<&MovePerson> {
        self.people
            .iter()
            .filter(|p| p.way_in == MoveWayIn::Blocked)
            .collect()
    }

    /// The people who need a one-time link.
    #[must_use]
    pub fn link_users(&self) -> Vec<UserId> {
        self.people
            .iter()
            .filter(|p| p.way_in == MoveWayIn::OneTimeLink)
            .map(|p| p.user_id)
            .collect()
    }

    /// Whether the move is refused: somebody is blocked, or no admin has a way in.
    #[must_use]
    pub fn blocks(&self) -> bool {
        !self.admin_has_way_in || !self.blocked().is_empty()
    }
}

#[derive(sqlx::FromRow)]
struct PersonRow {
    id: Uuid,
    email: String,
    display_name: String,
    role: String,
}

fn trim_issuer(issuer: &str) -> &str {
    issuer.trim_end_matches('/')
}

/// Whether `provider` works at the target as far as configuration goes (the test is separate).
fn exists_at_target(provider: &AuthProvider, target: &MoveTarget) -> bool {
    if provider.kind != ProviderKind::Oidc {
        return false;
    }
    match provider.credential_source {
        // Its client secret moves with the bundle.
        CredentialSource::Database => {
            provider.enabled_explicit.unwrap_or(false) && provider.has_secret
        }
        // The source's file configuration does not move: the target must report the same
        // issuer and client id, and a `NULL` follows the target (which has the provider).
        CredentialSource::Config => {
            provider.enabled_explicit.unwrap_or(true)
                && target.file_providers.iter().any(|f| {
                    Some(trim_issuer(&f.issuer)) == provider.issuer_url.as_deref().map(trim_issuer)
                        && Some(&f.client_id) == provider.client_id.as_ref()
                })
        }
    }
}

impl Identity {
    /// Who would be locked out at `target`: every active person's way in, whether some admin has
    /// one, and whether password sign-in is on there. `tested` holds the ids of the providers that
    /// passed the test at `target.origin` in this attempt.
    ///
    /// Admin only. Seeds the registry rows of the configuration-managed providers (like the
    /// admin list does), so that every provider has an id to test.
    ///
    /// # Errors
    /// [`IdentityError::NotFound`] for anyone but an admin; a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn move_sign_in_check(
        &self,
        cx: &Ctx,
        target: &MoveTarget,
        tested: &[Uuid],
    ) -> Result<MoveSignInCheck, IdentityError> {
        require_admin(cx.principal()).map_err(|_| IdentityError::NotFound)?;
        // Listing seeds the rows with ids; the effective list is read after it.
        let providers = self.list_auth_providers(cx).await?;
        let tested: HashSet<Uuid> = tested.iter().copied().collect();

        let password_on = providers
            .iter()
            .find(|p| p.kind == ProviderKind::Password)
            .and_then(|p| p.enabled_explicit)
            .unwrap_or(target.password);
        let passkey_row_on = providers
            .iter()
            .find(|p| p.kind == ProviderKind::Passkey)
            .is_some_and(|p| p.enabled_explicit.unwrap_or(false));
        let same_host = Url::parse(&target.origin)
            .ok()
            .and_then(|u| RelyingParty::from_origin(&u))
            .zip(self.passkey_relying_party())
            .is_some_and(|(there, here)| there.id == here.id);
        let passkey_works = target.passkey && passkey_row_on && same_host;
        let magic_now = providers
            .iter()
            .any(|p| p.kind == ProviderKind::MagicLink && p.enabled);

        // The providers that count at the target: existing there and tested.
        let works: Vec<&AuthProvider> = providers
            .iter()
            .filter(|p| exists_at_target(p, target))
            .filter(|p| p.id.is_some_and(|id| tested.contains(&id)))
            .collect();
        let google_works = works.iter().any(|p| p.preset == Some(Preset::Google));

        let mut tx = Tx::begin(self.db(), SCHEMA, &self.system_cx()).await?;
        let rows: Vec<PersonRow> = sqlx::query_as(
            "SELECT id, email, display_name, role FROM identity.\"user\"
             WHERE status = 'active' AND NOT is_system
             ORDER BY (role = 'admin') DESC, lower(display_name), id",
        )
        .fetch_all(&mut *tx)
        .await?;
        let mut people = Vec::with_capacity(rows.len());
        for row in rows {
            let snap = snapshot(&mut tx, row.id).await?;
            let mut current = Vec::new();
            let mut keeps = None;
            let mut keep = |method: MoveMethod, works: bool| {
                if works && keeps.is_none() {
                    keeps = Some(method);
                }
            };
            if snap.password_set {
                current.push(MoveMethod::Password);
                keep(MoveMethod::Password, password_on);
            }
            if snap.passkeys > 0 {
                current.push(MoveMethod::Passkey);
                keep(MoveMethod::Passkey, passkey_works);
            }
            if snap.google_sub.is_some() {
                current.push(MoveMethod::Google);
                keep(MoveMethod::Google, google_works);
            }
            for identity in &snap.rows {
                let method = MoveMethod::Provider(identity.slug.clone());
                current.push(method.clone());
                keep(
                    method,
                    works.iter().any(|p| p.id == Some(identity.provider_id)),
                );
            }
            if magic_now {
                current.push(MoveMethod::MagicLink);
            }
            let way_in = match keeps {
                Some(method) => MoveWayIn::KeepsWorking(method),
                None if password_on => MoveWayIn::OneTimeLink,
                None => MoveWayIn::Blocked,
            };
            people.push(MovePerson {
                user_id: UserId::from_uuid(row.id),
                display_name: row.display_name,
                email: row.email,
                role: row
                    .role
                    .parse::<Role>()
                    .map_err(|_| IdentityError::Internal("unknown role in the database"))?,
                current,
                way_in,
            });
        }
        tx.rollback().await?;

        let admin_has_way_in = people
            .iter()
            .any(|p| p.role == Role::Admin && p.way_in != MoveWayIn::Blocked);
        let providers = providers
            .iter()
            .filter(|p| p.kind == ProviderKind::Oidc)
            .filter_map(|p| {
                let id = p.id?;
                Some(MoveProvider {
                    id,
                    slug: p.slug.clone(),
                    display_name: p.display_name.clone(),
                    file_configured: p.credential_source == CredentialSource::Config,
                    testable: exists_at_target(p, target),
                    tested: tested.contains(&id),
                })
            })
            .collect();
        Ok(MoveSignInCheck {
            people,
            admin_has_way_in,
            password_on_after_move: password_on,
            providers,
        })
    }
}

impl Identity {
    /// Reads one sealed provider client secret and opens it with the key this instance was built
    /// with (`[identity] provider_secret_key`), for the move's key self-check (plan D5).
    /// `Empty` when no provider has a secret; `Failed` when one exists and the key is missing or
    /// does not open it. The text names the store, never a value.
    ///
    /// # Errors
    /// A database failure.
    pub async fn probe_provider_secret(&self) -> Result<wrapt_core::KeyProbe, IdentityError> {
        use wrapt_core::KeyProbe;
        const STORE: &str = "identity.auth_provider_secret";
        let mut tx = Tx::begin(self.db(), SCHEMA, &self.system_cx()).await?;
        let row: Option<(Uuid, String, Vec<u8>, Vec<u8>)> = sqlx::query_as(
            "SELECT s.provider_id, p.slug, s.ciphertext, s.nonce
             FROM identity.auth_provider_secret s
             JOIN identity.auth_provider p ON p.id = s.provider_id
             ORDER BY s.provider_id LIMIT 1",
        )
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        let Some((id, slug, ciphertext, nonce)) = row else {
            return Ok(KeyProbe::Empty);
        };
        Ok(
            match self.provider_secrets().open(id, &slug, &ciphertext, &nonce) {
                Ok(_) => KeyProbe::Ok,
                Err(IdentityError::ServiceUnavailable(_)) => {
                    KeyProbe::Failed(format!("{STORE} has rows but no key is configured"))
                }
                Err(_) => {
                    KeyProbe::Failed(format!("{STORE} cannot be opened with the configured key"))
                }
            },
        )
    }
}

impl Identity {
    /// How many people have a live session that was seen since `since`: the move's estimate of
    /// who is connected (plan D13). Admin only.
    ///
    /// # Errors
    /// [`IdentityError::NotFound`] for anyone but an admin; a database failure.
    pub async fn people_seen_since(
        &self,
        cx: &Ctx,
        since: wrapt_core::time::Timestamp,
    ) -> Result<u64, IdentityError> {
        require_admin(cx.principal()).map_err(|_| IdentityError::NotFound)?;
        let mut tx = Tx::begin(self.db(), SCHEMA, &self.system_cx()).await?;
        let n: i64 = sqlx::query_scalar(
            "SELECT count(DISTINCT s.user_id) FROM identity.session s
             JOIN identity.\"user\" u ON u.id = s.user_id
             WHERE s.revoked_at IS NULL AND s.last_seen_at >= $1 AND s.expires_at > $2
               AND u.status = 'active' AND NOT u.is_system",
        )
        .bind(since)
        .bind(cx.now())
        .fetch_one(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(u64::try_from(n).unwrap_or(0))
    }
}
