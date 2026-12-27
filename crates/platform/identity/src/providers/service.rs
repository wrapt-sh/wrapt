//! The registry service: the effective provider list the sign-in path reads, and the admin
//! functions that change it (admin role; a fresh sign-in for every change).
//!
//! The effective list is the rows of `identity.auth_provider` plus a virtual row for `google` (when
//! `[identity.google]` is set) and for `password` that have no row yet, so an instance works with
//! the table empty. The first admin list or read seeds those two rows so they have ids. `enabled`
//! is three-valued: NULL follows the configuration, `true` and `false` are an admin's choice.

use sqlx::{AssertSqlSafe, FromRow, Row as _};
use uuid::Uuid;
use wrapt_authz::{require_admin, require_step_up};
use wrapt_config::Secret;
use wrapt_core::id::UserId;
use wrapt_core::time::Timestamp;
use wrapt_core::{Ctx, Version, VersionConflict};
use wrapt_db::{DbError, Tx};

use super::model::{
    AuthProvider, CredentialSource, MAGIC_LINK_ID, MAGIC_LINK_LOCK, MAGIC_LINK_SLUG,
    NewAuthProvider, Preset, ProviderCredentials, ProviderKind, UpdateAuthProvider, default_scopes,
    valid_client_id, valid_display_name, valid_display_order, valid_issuer, valid_scopes,
    valid_slug,
};
use super::test::{self, ProviderTestResult, ProviderTestTarget};
use crate::events::IdentityEvent;
use crate::web::oidc::{callback_url, draft_callback_url};
use crate::{Identity, IdentityError, SCHEMA};

/// Where the seeded rows sort: Google first, a password last.
const GOOGLE_ORDER: i64 = 10;
const PASSWORD_ORDER: i64 = 900;
/// The email link sorts after the password form.
const MAGIC_ORDER: i64 = 950;
const MAGIC_NAME: &str = "Email link";
const DEFAULT_ORDER: i64 = 100;
/// The longest client secret accepted.
const SECRET_MAX: usize = 4096;

const COLUMNS: &str = "p.id, p.slug, p.kind, p.preset, p.display_name, p.issuer_url, p.client_id, \
    p.scopes, p.enabled, p.trusted_for_email, p.display_order, p.credential_source, p.revision, \
    p.created_at, p.updated_at, \
    EXISTS (SELECT 1 FROM identity.auth_provider_secret s WHERE s.provider_id = p.id) AS has_secret";

#[derive(FromRow)]
struct Row {
    id: Uuid,
    slug: String,
    kind: String,
    preset: Option<String>,
    display_name: String,
    issuer_url: Option<String>,
    client_id: Option<String>,
    scopes: Vec<String>,
    enabled: Option<bool>,
    trusted_for_email: bool,
    display_order: i64,
    credential_source: String,
    revision: i64,
    created_at: Timestamp,
    updated_at: Timestamp,
    has_secret: bool,
}

/// Reads admin access: admin role (a PAT of an admin counts), nothing else. A member learns nothing
/// about the registry (`not_found`, ADR-0004).
fn authorize_read(cx: &Ctx) -> Result<(), IdentityError> {
    require_admin(cx.principal()).map_err(|_| IdentityError::NotFound)
}

/// Changes need the admin role and a fresh sign-in.
fn authorize_write(cx: &Ctx) -> Result<(), IdentityError> {
    authorize_read(cx)?;
    require_step_up(cx.principal(), cx.now())?;
    Ok(())
}

/// Deletes every session whose sign-in method is `passkey` and the logins that reference a session
/// or carry that method; returns the people whose cached sessions must be dropped.
async fn end_passkey_sessions(tx: &mut Tx) -> Result<Vec<Uuid>, IdentityError> {
    sqlx::query(
        "DELETE FROM identity.cli_login WHERE session_id IN
             (SELECT id FROM identity.session WHERE sign_in_method = 'passkey')",
    )
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "DELETE FROM identity.desktop_login WHERE sign_in_method = 'passkey' OR session_id IN
             (SELECT id FROM identity.session WHERE sign_in_method = 'passkey')",
    )
    .execute(&mut **tx)
    .await?;
    let users = sqlx::query_scalar(
        "DELETE FROM identity.session WHERE sign_in_method = 'passkey' RETURNING user_id",
    )
    .fetch_all(&mut **tx)
    .await?;
    Ok(users)
}

fn unique_to_conflict(e: IdentityError) -> IdentityError {
    if e.is_unique_violation() {
        IdentityError::Conflict("provider_exists")
    } else {
        e
    }
}

impl Identity {
    fn provider_from_row(&self, row: Row) -> Result<AuthProvider, IdentityError> {
        let kind = ProviderKind::from_stored(&row.kind)?;
        let source = CredentialSource::from_stored(&row.credential_source)?;
        let preset = row.preset.as_deref().map(Preset::from_stored).transpose()?;
        let google = &self.config().google;
        let (enabled, issuer_url, client_id, has_secret) = match (kind, source) {
            (ProviderKind::Password, _) => (
                row.enabled.unwrap_or(self.config().password.enabled),
                None,
                None,
                false,
            ),
            // The row exists only while an admin has the method enabled; it has no credentials.
            (ProviderKind::Passkey, _) => (row.enabled.unwrap_or(false), None, None, false),
            // The row exists only while an administrator has the method on; without a mail
            // notifier it cannot work, so it reads as off (OS6i).
            (ProviderKind::MagicLink, _) => (
                row.enabled.unwrap_or(true) && self.magic_notifier().is_some(),
                None,
                None,
                false,
            ),
            // Credentials come from the configuration on every request; an explicit `true` cannot
            // make a provider work without them.
            (ProviderKind::Oidc, CredentialSource::Config) => (
                row.enabled.unwrap_or(true) && google.enabled(),
                Some(google.issuer_url.as_str().to_owned()),
                Some(google.client_id.clone()),
                google.enabled(),
            ),
            (ProviderKind::Oidc, CredentialSource::Database) => (
                row.enabled.unwrap_or(false),
                row.issuer_url,
                row.client_id,
                row.has_secret,
            ),
        };
        Ok(AuthProvider {
            id: Some(row.id),
            slug: row.slug,
            kind,
            preset,
            display_name: row.display_name,
            issuer_url,
            client_id,
            scopes: if kind == ProviderKind::MagicLink {
                Vec::new()
            } else {
                row.scopes
            },
            enabled,
            enabled_explicit: row.enabled,
            trusted_for_email: row.trusted_for_email && kind != ProviderKind::MagicLink,
            display_order: row.display_order,
            credential_source: source,
            has_secret,
            revision: row.revision,
            created_at: Some(row.created_at),
            updated_at: Some(row.updated_at),
        })
    }

    /// The providers known only from the configuration, for an instance whose table has no row of
    /// theirs yet.
    /// The disabled entry of the email link, shown while no row exists. It persists nothing; its
    /// id is fixed so `:enable` and `:disable` accept it before and after the row exists.
    fn virtual_magic_link() -> AuthProvider {
        AuthProvider {
            id: Some(MAGIC_LINK_ID),
            slug: MAGIC_LINK_SLUG.to_owned(),
            kind: ProviderKind::MagicLink,
            preset: None,
            display_name: MAGIC_NAME.to_owned(),
            issuer_url: None,
            client_id: None,
            scopes: Vec::new(),
            enabled: false,
            enabled_explicit: None,
            trusted_for_email: false,
            display_order: MAGIC_ORDER,
            credential_source: CredentialSource::Config,
            has_secret: false,
            revision: 0,
            created_at: None,
            updated_at: None,
        }
    }

    fn virtual_providers(
        &self,
        have_google: bool,
        have_password: bool,
        have_magic: bool,
    ) -> Vec<AuthProvider> {
        let google = &self.config().google;
        let mut out = Vec::new();
        if !have_google && google.enabled() {
            out.push(AuthProvider {
                id: None,
                slug: "google".to_owned(),
                kind: ProviderKind::Oidc,
                preset: Some(Preset::Google),
                display_name: "Google".to_owned(),
                issuer_url: Some(google.issuer_url.as_str().to_owned()),
                client_id: Some(google.client_id.clone()),
                scopes: default_scopes(),
                enabled: true,
                enabled_explicit: None,
                trusted_for_email: true,
                display_order: GOOGLE_ORDER,
                credential_source: CredentialSource::Config,
                has_secret: true,
                revision: 0,
                created_at: None,
                updated_at: None,
            });
        }
        if !have_password {
            out.push(AuthProvider {
                id: None,
                slug: "password".to_owned(),
                kind: ProviderKind::Password,
                preset: None,
                display_name: "Password".to_owned(),
                issuer_url: None,
                client_id: None,
                scopes: Vec::new(),
                enabled: self.config().password.enabled,
                enabled_explicit: None,
                trusted_for_email: false,
                display_order: PASSWORD_ORDER,
                credential_source: CredentialSource::Config,
                has_secret: false,
                revision: 0,
                created_at: None,
                updated_at: None,
            });
        }
        if !have_magic {
            out.push(Self::virtual_magic_link());
        }
        out
    }

    /// Every sign-in provider as the sign-in path sees it: the stored rows merged with the
    /// configuration defaults, by `display_order` then slug. Enabled or not; the caller filters.
    /// Reads only; works with an empty table.
    ///
    /// # Errors
    /// A database failure.
    #[tracing::instrument(skip_all)]
    pub async fn effective_providers(&self) -> Result<Vec<AuthProvider>, IdentityError> {
        let cx = self.system_cx();
        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        let rows = load_rows(&mut tx).await?;
        tx.rollback().await?;
        self.merge(rows)
    }

    fn merge(&self, rows: Vec<Row>) -> Result<Vec<AuthProvider>, IdentityError> {
        let have_google = rows.iter().any(|r| r.preset.as_deref() == Some("google"));
        let have_password = rows.iter().any(|r| r.kind == "password");
        let have_magic = rows.iter().any(|r| r.kind == "magic_link");
        let mut out = rows
            .into_iter()
            .map(|r| self.provider_from_row(r))
            .collect::<Result<Vec<_>, _>>()?;
        out.extend(self.virtual_providers(have_google, have_password, have_magic));
        out.sort_by(|a, b| (a.display_order, &a.slug).cmp(&(b.display_order, &b.slug)));
        Ok(out)
    }

    /// Whether password sign-in is on: the row's explicit value, else `[identity.password] enabled`.
    ///
    /// # Errors
    /// A database failure.
    pub async fn password_enabled(&self) -> Result<bool, IdentityError> {
        Ok(self
            .effective_providers()
            .await?
            .iter()
            .find(|p| p.kind == ProviderKind::Password)
            .map_or(self.config().password.enabled, |p| p.enabled))
    }

    /// Whether the email link is on: its registry row exists and a mail notifier is installed.
    ///
    /// # Errors
    /// A database failure.
    pub async fn magic_link_enabled(&self) -> Result<bool, IdentityError> {
        Ok(self
            .effective_providers()
            .await?
            .iter()
            .any(|p| p.kind == ProviderKind::MagicLink && p.enabled))
    }

    /// Creates the rows of the configuration-managed providers when they are missing
    /// (`ON CONFLICT DO NOTHING`, so concurrent callers agree).
    async fn seed(&self, tx: &mut Tx, now: Timestamp) -> Result<(), IdentityError> {
        if self.config().google.enabled() {
            sqlx::query(
                "INSERT INTO identity.auth_provider
                     (id, slug, kind, preset, display_name, trusted_for_email, display_order,
                      credential_source, created_at, updated_at)
                 VALUES ($1, 'google', 'oidc', 'google', 'Google', true, $2, 'config', $3, $3)
                 ON CONFLICT DO NOTHING",
            )
            .bind(Uuid::now_v7())
            .bind(GOOGLE_ORDER)
            .bind(now)
            .execute(&mut **tx)
            .await?;
        }
        sqlx::query(
            "INSERT INTO identity.auth_provider
                 (id, slug, kind, display_name, trusted_for_email, display_order,
                  credential_source, created_at, updated_at)
             VALUES ($1, 'password', 'password', 'Password', false, $2, 'config', $3, $3)
             ON CONFLICT DO NOTHING",
        )
        .bind(Uuid::now_v7())
        .bind(PASSWORD_ORDER)
        .bind(now)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    /// The registry for an admin: seeds the configuration-managed rows on first use, so every
    /// provider has an id.
    ///
    /// # Errors
    /// [`IdentityError::NotFound`] for anyone but an admin; a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn list_auth_providers(&self, cx: &Ctx) -> Result<Vec<AuthProvider>, IdentityError> {
        authorize_read(cx)?;
        let mut tx = Tx::begin(self.db(), SCHEMA, cx).await?;
        self.seed(&mut tx, cx.now()).await?;
        let rows = load_rows(&mut tx).await?;
        tx.commit().await?;
        self.merge(rows)
    }

    /// One provider for an admin (seeding as [`list_auth_providers`](Self::list_auth_providers)).
    ///
    /// # Errors
    /// [`IdentityError::NotFound`] for anyone but an admin or for an unknown id; a database failure.
    #[tracing::instrument(skip_all, fields(provider_id = %id))]
    pub async fn get_auth_provider(
        &self,
        cx: &Ctx,
        id: Uuid,
    ) -> Result<AuthProvider, IdentityError> {
        authorize_read(cx)?;
        let mut tx = Tx::begin(self.db(), SCHEMA, cx).await?;
        self.seed(&mut tx, cx.now()).await?;
        let Some(row) = load_row(&mut tx, id, false).await? else {
            tx.commit().await?;
            if id == MAGIC_LINK_ID {
                return Ok(Self::virtual_magic_link());
            }
            return Err(IdentityError::NotFound);
        };
        tx.commit().await?;
        self.provider_from_row(row)
    }

    /// Tests an OIDC issuer (OS6g-3): discovery, issuer, endpoints and keys, read the way the live
    /// sign-in reads them. A failure of any check is an answer, not an error; the client secret is
    /// neither read nor accepted. The test is recorded as `AuthProviderTested` (closed codes only,
    /// never the issuer URL) in its own transaction.
    ///
    /// # Errors
    /// [`IdentityError::NotFound`] (not an admin, or an unknown provider), `step_up_required`,
    /// [`IdentityError::Invalid`] (a bad issuer or slug, or a provider that is not OIDC), or a
    /// database failure.
    #[tracing::instrument(skip_all)]
    pub async fn test_auth_provider(
        &self,
        cx: &Ctx,
        target: ProviderTestTarget,
    ) -> Result<ProviderTestResult, IdentityError> {
        authorize_write(cx)?;
        let (provider_id, slug, issuer_url, probe_issuer, redirect_uri) = match target {
            ProviderTestTarget::Provider(id) => {
                let provider = self.get_auth_provider(cx, id).await?;
                let (ProviderKind::Oidc, Some(issuer)) =
                    (provider.kind, provider.issuer_url.clone())
                else {
                    return Err(IdentityError::Invalid(
                        "only an OIDC provider has an issuer",
                    ));
                };
                // As the sign-in's discovery does: a configured URL is trimmed, a registry
                // issuer is used as the admin typed it.
                let probe = if provider.credential_source == CredentialSource::Config {
                    issuer.trim_end_matches('/').to_owned()
                } else {
                    issuer.clone()
                };
                let redirect = callback_url(self.config(), &provider);
                (
                    provider.id,
                    Some(provider.slug),
                    issuer,
                    probe,
                    Some(redirect),
                )
            }
            ProviderTestTarget::Draft { issuer_url, slug } => {
                let issuer = valid_issuer(&issuer_url)?;
                let redirect = match &slug {
                    Some(slug) => {
                        valid_slug(slug)?;
                        Some(draft_callback_url(self.config(), slug))
                    }
                    None => None,
                };
                (None, slug, issuer.clone(), issuer, redirect)
            }
        };
        let client = self
            .web()
            .provider
            .probe_client(test::REQUEST_TIMEOUT)
            .await
            .map_err(|_| IdentityError::Internal("the test client could not be built"))?;
        let checks = test::run(client, &probe_issuer).await;
        let ok = checks.iter().all(|c| c.status == test::CheckStatus::Pass);
        let mut tx = Tx::begin(self.db(), SCHEMA, cx).await?;
        self.sink()
            .record(
                &mut tx,
                IdentityEvent::AuthProviderTested {
                    provider_id,
                    slug,
                    ok,
                    failed: test::failed_codes(&checks),
                    by: cx.principal().user_id,
                },
            )
            .await?;
        tx.commit().await?;
        Ok(ProviderTestResult {
            ok,
            issuer_url,
            redirect_uri,
            checks,
        })
    }

    /// Creates a provider. It is off (`enabled = false`) until an admin enables it, and has no
    /// secret until one is set. The passkey method is the exception: its row is created enabled
    /// (creating it is enabling the method) and needs `[identity.passkey] enabled` and a usable
    /// public origin (`passkey_not_released`, `passkey_origin_unsupported`).
    ///
    /// # Errors
    /// [`IdentityError::NotFound`] (not an admin), `step_up_required`, [`IdentityError::Invalid`]
    /// for a bad slug, issuer, client id, name or scopes, [`IdentityError::Conflict`] when the slug
    /// is taken or a password or Google row exists, or a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn create_auth_provider(
        &self,
        cx: &Ctx,
        input: NewAuthProvider,
    ) -> Result<AuthProvider, IdentityError> {
        authorize_write(cx)?;
        let name = valid_display_name(&input.display_name)?;
        valid_slug(&input.slug)?;
        let order = valid_display_order(input.display_order.unwrap_or(DEFAULT_ORDER))?;
        let (issuer, client, scopes, source, trusted) = match input.kind {
            ProviderKind::MagicLink => {
                return Err(IdentityError::Invalid(
                    "the email link is turned on and off, never created",
                ));
            }
            ProviderKind::Password => {
                if input.slug != "password"
                    || input.preset.is_some()
                    || input.issuer_url.is_some()
                    || input.client_id.is_some()
                    || input.scopes.is_some()
                {
                    return Err(IdentityError::Invalid(
                        "a password provider has the slug password and no issuer, client or scopes",
                    ));
                }
                (None, None, Vec::new(), CredentialSource::Config, false)
            }
            ProviderKind::Passkey => {
                if input.slug != "passkey"
                    || input.preset.is_some()
                    || input.issuer_url.is_some()
                    || input.client_id.is_some()
                    || input.scopes.is_some()
                {
                    return Err(IdentityError::Invalid(
                        "a passkey provider has the slug passkey and no issuer, client or scopes",
                    ));
                }
                // The row is the admin's "on" (plan P8, P9): it exists only while the method is
                // enabled, and only once the operator has released the feature.
                if !self.config().passkey.enabled {
                    return Err(IdentityError::Conflict("passkey_not_released"));
                }
                if self.passkey_relying_party().is_none() {
                    return Err(IdentityError::Conflict("passkey_origin_unsupported"));
                }
                (None, None, Vec::new(), CredentialSource::Config, false)
            }
            ProviderKind::Oidc => {
                match input.preset {
                    Some(Preset::Google) if input.slug != "google" => {
                        return Err(IdentityError::Invalid(
                            "the Google preset has the slug google",
                        ));
                    }
                    None if matches!(input.slug.as_str(), "google" | "password" | "passkey") => {
                        return Err(IdentityError::Invalid("the slug is reserved"));
                    }
                    _ => {}
                }
                let issuer = valid_issuer(input.issuer_url.as_deref().unwrap_or(""))?;
                let client = valid_client_id(input.client_id.as_deref().unwrap_or(""))?;
                let scopes = match &input.scopes {
                    Some(s) => valid_scopes(s)?,
                    None => default_scopes(),
                };
                let trusted = input
                    .trusted_for_email
                    .unwrap_or(input.preset == Some(Preset::Google));
                (
                    Some(issuer),
                    Some(client),
                    scopes,
                    CredentialSource::Database,
                    trusted,
                )
            }
        };
        let id = Uuid::now_v7();
        let now = cx.now();
        let mut tx = Tx::begin(self.db(), SCHEMA, cx).await?;
        self.seed(&mut tx, now).await?;
        if input.kind == ProviderKind::Passkey {
            // An OIDC provider may hold the slug from before the kind existed (the migration does
            // not reserve it retroactively): say so instead of a generic conflict.
            let holder: Option<String> = sqlx::query_scalar(
                "SELECT kind FROM identity.auth_provider WHERE slug = 'passkey'",
            )
            .fetch_optional(&mut *tx)
            .await?;
            if holder.is_some_and(|kind| kind != ProviderKind::Passkey.as_str()) {
                return Err(IdentityError::Conflict("passkey_slug_taken"));
            }
        }
        sqlx::query(
            "INSERT INTO identity.auth_provider
                 (id, slug, kind, preset, display_name, issuer_url, client_id, scopes, enabled,
                  trusted_for_email, display_order, credential_source, created_by, created_at,
                  updated_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $14, $9, $10, $11, $12, $13, $13)",
        )
        .bind(id)
        .bind(&input.slug)
        .bind(input.kind.as_str())
        .bind(input.preset.map(Preset::as_str))
        .bind(&name)
        .bind(&issuer)
        .bind(&client)
        .bind(&scopes)
        .bind(trusted)
        .bind(order)
        .bind(source.as_str())
        .bind(cx.principal().user_id.as_uuid())
        .bind(now)
        // Everything starts off except the passkey method, whose row exists only while it is on.
        .bind(input.kind == ProviderKind::Passkey)
        .execute(&mut *tx)
        .await
        .map_err(IdentityError::from)
        .map_err(unique_to_conflict)?;
        self.sink()
            .record(
                &mut tx,
                IdentityEvent::AuthProviderCreated {
                    provider_id: id,
                    slug: input.slug.clone(),
                    kind: input.kind.as_str(),
                    by: cx.principal().user_id,
                },
            )
            .await?;
        let row = load_row(&mut tx, id, false)
            .await?
            .ok_or(IdentityError::NotFound)?;
        tx.commit().await?;
        self.provider_from_row(row)
    }

    /// Changes the fields named in `input`. The issuer is immutable (`issuer_immutable`); a
    /// configuration-sourced row accepts only `display_name`, `trusted_for_email` and
    /// `display_order` (`managed_by_configuration` otherwise). With `expected_revision`, a stale one
    /// is a `version_conflict`. A change that alters nothing writes nothing.
    ///
    /// # Errors
    /// [`IdentityError::NotFound`], `step_up_required`, [`IdentityError::Invalid`],
    /// [`IdentityError::Conflict`], a version conflict or a database failure.
    #[tracing::instrument(skip_all, fields(provider_id = %id))]
    pub async fn update_auth_provider(
        &self,
        cx: &Ctx,
        id: Uuid,
        input: UpdateAuthProvider,
        expected_revision: Option<Version>,
    ) -> Result<AuthProvider, IdentityError> {
        authorize_write(cx)?;
        let name = input
            .display_name
            .as_deref()
            .map(valid_display_name)
            .transpose()?;
        let client = input
            .client_id
            .as_deref()
            .map(valid_client_id)
            .transpose()?;
        let scopes = input.scopes.as_deref().map(valid_scopes).transpose()?;
        let order = input.display_order.map(valid_display_order).transpose()?;
        let issuer = input.issuer_url.as_deref().map(valid_issuer).transpose()?;

        let mut tx = Tx::begin(self.db(), SCHEMA, cx).await?;
        self.seed(&mut tx, cx.now()).await?;
        let Some(row) = load_row(&mut tx, id, true).await? else {
            tx.rollback().await?;
            return self.update_absent_magic_link(id, &input);
        };
        check_revision(&row, expected_revision)?;
        let kind = ProviderKind::from_stored(&row.kind)?;
        let source = CredentialSource::from_stored(&row.credential_source)?;
        let credential_fields = issuer.is_some() || client.is_some() || scopes.is_some();
        if kind == ProviderKind::MagicLink
            && (credential_fields || input.trusted_for_email.is_some())
        {
            return Err(IdentityError::Invalid(
                "the email link has no issuer, client, scopes or email matching",
            ));
        }
        if credential_fields {
            if kind != ProviderKind::Oidc {
                return Err(IdentityError::Invalid(
                    "only an OIDC provider has an issuer, client or scopes",
                ));
            }
            if source == CredentialSource::Config {
                return Err(IdentityError::Conflict("managed_by_configuration"));
            }
        }
        if let Some(issuer) = &issuer
            && row.issuer_url.as_deref() != Some(issuer.as_str())
        {
            return Err(IdentityError::Conflict("issuer_immutable"));
        }
        // What really changes, in a fixed order.
        let mut changed: Vec<&'static str> = Vec::new();
        let new_name = name.filter(|n| *n != row.display_name);
        let new_client = client.filter(|c| row.client_id.as_deref() != Some(c.as_str()));
        let new_scopes = scopes.filter(|s| *s != row.scopes);
        let new_trusted = input
            .trusted_for_email
            .filter(|t| *t != row.trusted_for_email);
        let new_order = order.filter(|o| *o != row.display_order);
        if new_name.is_some() {
            changed.push("display_name");
        }
        if new_client.is_some() {
            changed.push("client_id");
        }
        if new_scopes.is_some() {
            changed.push("scopes");
        }
        if new_trusted.is_some() {
            changed.push("trusted_for_email");
        }
        if new_order.is_some() {
            changed.push("display_order");
        }
        if changed.is_empty() {
            tx.rollback().await?;
            return self.provider_from_row(row);
        }
        sqlx::query(
            "UPDATE identity.auth_provider SET
                 display_name = COALESCE($2, display_name),
                 client_id = COALESCE($3, client_id),
                 scopes = COALESCE($4, scopes),
                 trusted_for_email = COALESCE($5, trusted_for_email),
                 display_order = COALESCE($6, display_order),
                 revision = revision + 1, updated_at = $7
             WHERE id = $1",
        )
        .bind(id)
        .bind(&new_name)
        .bind(&new_client)
        .bind(&new_scopes)
        .bind(new_trusted)
        .bind(new_order)
        .bind(cx.now())
        .execute(&mut *tx)
        .await?;
        self.sink()
            .record(
                &mut tx,
                IdentityEvent::AuthProviderUpdated {
                    provider_id: id,
                    slug: row.slug.clone(),
                    changed,
                    by: cx.principal().user_id,
                },
            )
            .await?;
        let row = load_row(&mut tx, id, false)
            .await?
            .ok_or(IdentityError::NotFound)?;
        tx.commit().await?;
        self.provider_from_row(row)
    }

    /// Makes an explicit choice: `true` or `false` replaces "follow the configuration". With
    /// `expected_revision`, a stale one is a `version_conflict`, checked under the row lock.
    /// Turning off the last enabled way to sign in (no other provider and password sign-in off) is
    /// `Conflict("last_sign_in_method_instance")`.
    /// Disabling the passkey method deletes its row (the returned value shows it off).
    ///
    /// # Errors
    /// [`IdentityError::NotFound`], `step_up_required`, a version conflict, the conflict above or a
    /// database failure.
    #[tracing::instrument(skip_all, fields(provider_id = %id, enabled))]
    pub async fn set_auth_provider_enabled(
        &self,
        cx: &Ctx,
        id: Uuid,
        enabled: bool,
        expected_revision: Option<Version>,
    ) -> Result<AuthProvider, IdentityError> {
        authorize_write(cx)?;
        if id == MAGIC_LINK_ID {
            return self
                .set_magic_link_enabled(cx, enabled, expected_revision)
                .await;
        }
        let mut tx = Tx::begin(self.db(), SCHEMA, cx).await?;
        // Turning a provider off must leave a way in: the guard reads every provider, so changes
        // of the instance's sign-in methods are serialised (two concurrent disables of the last
        // two cannot both pass).
        if !enabled {
            crate::sign_in_methods::lock_instance(&mut tx).await?;
        }
        self.seed(&mut tx, cx.now()).await?;
        let row = load_row(&mut tx, id, true)
            .await?
            .ok_or(IdentityError::NotFound)?;
        check_revision(&row, expected_revision)?;
        if row.enabled == Some(enabled) {
            tx.rollback().await?;
            return self.provider_from_row(row);
        }
        if !enabled {
            let providers = self.merge(load_rows(&mut tx).await?)?;
            let on_now = providers
                .iter()
                .any(|p| p.id == Some(id) && self.is_way_in(p));
            let another_way_in = providers
                .iter()
                .any(|p| p.id != Some(id) && self.is_way_in(p));
            if on_now && !another_way_in {
                return Err(IdentityError::Conflict("last_sign_in_method_instance"));
            }
        }
        if !enabled && row.kind == ProviderKind::Passkey.as_str() {
            // Disabling the passkey method deletes its row (plan P8, P9): an older release cannot
            // decode the kind, so no disabled row may be left behind.
            sqlx::query("DELETE FROM identity.auth_provider WHERE id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            // The same goes for the sessions it started (rollback safety, plan P9): the previous
            // release cannot decode the sign-in method `passkey` in `/me/sessions`, so every row of
            // that method goes, with the rows that point at those sessions.
            let evict = end_passkey_sessions(&mut tx).await?;
            self.sink()
                .record(
                    &mut tx,
                    IdentityEvent::AuthProviderDisabled {
                        provider_id: id,
                        slug: row.slug.clone(),
                        by: cx.principal().user_id,
                    },
                )
                .await?;
            tx.commit().await?;
            for user in evict {
                self.evict_user(UserId::from_uuid(user));
            }
            return self.provider_from_row(Row {
                enabled: Some(false),
                ..row
            });
        }
        sqlx::query(
            "UPDATE identity.auth_provider SET enabled = $2, revision = revision + 1, updated_at = $3
             WHERE id = $1",
        )
        .bind(id)
        .bind(enabled)
        .bind(cx.now())
        .execute(&mut *tx)
        .await?;
        let (provider_id, slug, by) = (id, row.slug.clone(), cx.principal().user_id);
        let event = if enabled {
            IdentityEvent::AuthProviderEnabled {
                provider_id,
                slug,
                by,
            }
        } else {
            IdentityEvent::AuthProviderDisabled {
                provider_id,
                slug,
                by,
            }
        };
        self.sink().record(&mut tx, event).await?;
        let row = load_row(&mut tx, id, false)
            .await?
            .ok_or(IdentityError::NotFound)?;
        tx.commit().await?;
        self.provider_from_row(row)
    }

    /// Seals and stores the client secret of a database-sourced OIDC provider (write-only: nothing
    /// returns it). The change is recorded as an update of the field `client_secret`, never of the
    /// value.
    ///
    /// # Errors
    /// [`IdentityError::NotFound`], `step_up_required`, [`IdentityError::Invalid`] for an empty or
    /// oversized secret or a password provider, a version conflict for a stale `expected_revision`, `managed_by_configuration` for a
    /// configuration-sourced row, [`IdentityError::ServiceUnavailable`] (`secret_store_unconfigured`)
    /// without `[identity] provider_secret_key`, or a database failure.
    #[tracing::instrument(skip_all, fields(provider_id = %id))]
    pub async fn set_auth_provider_secret(
        &self,
        cx: &Ctx,
        id: Uuid,
        secret: Secret,
        expected_revision: Option<Version>,
    ) -> Result<AuthProvider, IdentityError> {
        authorize_write(cx)?;
        let mut tx = Tx::begin(self.db(), SCHEMA, cx).await?;
        self.seed(&mut tx, cx.now()).await?;
        let row = load_row(&mut tx, id, true)
            .await?
            .ok_or(IdentityError::NotFound)?;
        check_revision(&row, expected_revision)?;
        if ProviderKind::from_stored(&row.kind)? != ProviderKind::Oidc {
            return Err(IdentityError::Invalid(
                "only an OIDC provider has a client secret",
            ));
        }
        if ProviderKind::from_stored(&row.kind)? == ProviderKind::MagicLink {
            return Err(IdentityError::Invalid(
                "the email link has no client secret",
            ));
        }
        if CredentialSource::from_stored(&row.credential_source)? == CredentialSource::Config {
            return Err(IdentityError::Conflict("managed_by_configuration"));
        }
        let text = secret.expose();
        if text.trim().is_empty() || text.len() > SECRET_MAX {
            return Err(IdentityError::Invalid(
                "the client secret must be 1 to 4096 characters",
            ));
        }
        let sealed = self.provider_secrets().seal(id, &row.slug, &secret)?;
        sqlx::query(
            "INSERT INTO identity.auth_provider_secret (provider_id, ciphertext, nonce, key_id, updated_at)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (provider_id) DO UPDATE SET
                 ciphertext = EXCLUDED.ciphertext, nonce = EXCLUDED.nonce,
                 key_id = EXCLUDED.key_id, updated_at = EXCLUDED.updated_at",
        )
        .bind(id)
        .bind(&sealed.ciphertext)
        .bind(&sealed.nonce)
        .bind(&sealed.key_id)
        .bind(cx.now())
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE identity.auth_provider SET revision = revision + 1, updated_at = $2 WHERE id = $1",
        )
        .bind(id)
        .bind(cx.now())
        .execute(&mut *tx)
        .await?;
        self.sink()
            .record(
                &mut tx,
                IdentityEvent::AuthProviderUpdated {
                    provider_id: id,
                    slug: row.slug.clone(),
                    changed: vec!["client_secret"],
                    by: cx.principal().user_id,
                },
            )
            .await?;
        let row = load_row(&mut tx, id, false)
            .await?
            .ok_or(IdentityError::NotFound)?;
        tx.commit().await?;
        self.provider_from_row(row)
    }

    /// An update of the email link while no row exists: nothing to change.
    fn update_absent_magic_link(
        &self,
        id: Uuid,
        input: &UpdateAuthProvider,
    ) -> Result<AuthProvider, IdentityError> {
        if id != MAGIC_LINK_ID {
            return Err(IdentityError::NotFound);
        }
        if input.issuer_url.is_some()
            || input.client_id.is_some()
            || input.scopes.is_some()
            || input.trusted_for_email.is_some()
        {
            return Err(IdentityError::Invalid(
                "the email link has no issuer, client, scopes or email matching",
            ));
        }
        if input.display_name.is_some() || input.display_order.is_some() {
            return Err(IdentityError::Conflict("magic_link_not_enabled"));
        }
        Ok(Self::virtual_magic_link())
    }

    /// Turns the email link on or off (the fixed id of the virtual entry). Enabling inserts the
    /// one managed row and needs a mail notifier (`mail_unavailable` otherwise). Disabling deletes
    /// the row, revokes every `magic_link` session, drops the method's unredeemed desktop codes
    /// and closes its open links, all in one transaction, so afterwards the database holds
    /// nothing a previous binary cannot read: that is the rollback procedure (ADR-0120).
    async fn set_magic_link_enabled(
        &self,
        cx: &Ctx,
        enabled: bool,
        expected_revision: Option<Version>,
    ) -> Result<AuthProvider, IdentityError> {
        if enabled && self.magic_notifier().is_none() {
            return Err(IdentityError::Conflict("mail_unavailable"));
        }
        let now = cx.now();
        let by = cx.principal().user_id;
        let mut tx = Tx::begin(self.db(), SCHEMA, cx).await?;
        // First, before any row: no request or confirmation is mid-transaction while this runs,
        // and none starts until it commits (they take the same lock shared).
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(MAGIC_LINK_LOCK)
            .execute(&mut *tx)
            .await?;
        let existing = load_row_by_slug(&mut tx, MAGIC_LINK_SLUG, true).await?;
        if let Some(row) = &existing {
            check_revision(row, expected_revision)?;
        }
        let mut evict = Vec::new();
        match (enabled, existing) {
            (true, Some(row)) => {
                tx.rollback().await?;
                return self.provider_from_row(row);
            }
            (false, None) => {
                tx.rollback().await?;
                return Ok(Self::virtual_magic_link());
            }
            (true, None) => {
                let inserted = sqlx::query(
                    "INSERT INTO identity.auth_provider
                         (id, slug, kind, display_name, trusted_for_email, display_order, enabled,
                          credential_source, created_by, created_at, updated_at)
                     VALUES ($1, $2, 'magic_link', $3, false, $4, true, 'config', $5, $6, $6)
                     ON CONFLICT DO NOTHING",
                )
                .bind(MAGIC_LINK_ID)
                .bind(MAGIC_LINK_SLUG)
                .bind(MAGIC_NAME)
                .bind(MAGIC_ORDER)
                .bind(by.as_uuid())
                .bind(now)
                .execute(&mut *tx)
                .await?
                .rows_affected();
                if inserted == 1 {
                    self.sink()
                        .record(
                            &mut tx,
                            IdentityEvent::AuthProviderEnabled {
                                provider_id: MAGIC_LINK_ID,
                                slug: MAGIC_LINK_SLUG.to_owned(),
                                by,
                            },
                        )
                        .await?;
                }
            }
            (false, Some(row)) => {
                // Turning the email link off must leave a way in, like any other provider (the
                // same instance lock and rule as `set_auth_provider_enabled`). A row that cannot
                // work on this node (no mail) is no way in, so it may always be removed.
                crate::sign_in_methods::lock_instance(&mut tx).await?;
                let providers = self.merge(load_rows(&mut tx).await?)?;
                let on_now = providers
                    .iter()
                    .any(|p| p.kind == ProviderKind::MagicLink && p.enabled);
                let another_way_in = providers
                    .iter()
                    .any(|p| p.kind != ProviderKind::MagicLink && self.is_way_in(p));
                if on_now && !another_way_in {
                    return Err(IdentityError::Conflict("last_sign_in_method_instance"));
                }
                let sessions: Vec<(Uuid, Uuid)> = sqlx::query_as(
                    "UPDATE identity.session SET revoked_at = $1, revoked_reason = 'provider_disabled'
                     WHERE sign_in_method = 'magic_link' AND revoked_at IS NULL
                     RETURNING id, user_id",
                )
                .bind(now)
                .fetch_all(&mut *tx)
                .await?;
                for (session_id, user) in sessions {
                    let user_id = wrapt_core::id::UserId::from_uuid(user);
                    self.sink()
                        .record(
                            &mut tx,
                            IdentityEvent::SessionRevoked {
                                user_id,
                                session_id,
                                reason: "provider_disabled".to_owned(),
                                by,
                            },
                        )
                        .await?;
                    evict.push(user_id);
                }
                sqlx::query(
                    "DELETE FROM identity.desktop_login WHERE sign_in_method = 'magic_link'",
                )
                .execute(&mut *tx)
                .await?;
                sqlx::query("UPDATE identity.magic_link SET used_at = $1 WHERE used_at IS NULL")
                    .bind(now)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("DELETE FROM identity.auth_provider WHERE id = $1")
                    .bind(row.id)
                    .execute(&mut *tx)
                    .await?;
                self.sink()
                    .record(
                        &mut tx,
                        IdentityEvent::AuthProviderDisabled {
                            provider_id: row.id,
                            slug: row.slug,
                            by,
                        },
                    )
                    .await?;
            }
        }
        let row = load_row_by_slug(&mut tx, MAGIC_LINK_SLUG, false).await?;
        tx.commit().await?;
        for user in evict {
            self.evict_user(user);
        }
        match row {
            Some(row) => self.provider_from_row(row),
            None => Ok(Self::virtual_magic_link()),
        }
    }

    /// The issuer, client id and secret the web layer uses to talk to `provider`: from
    /// `[identity.google]` for a configuration-sourced row, else the row and its opened secret.
    ///
    /// # Errors
    /// [`IdentityError::Invalid`] for a password provider, [`IdentityError::ServiceUnavailable`]
    /// (`provider_not_configured`, or `secret_store_unconfigured` when a sealed secret exists but no
    /// key is configured), [`IdentityError::Internal`] when the sealed value does not open (wrong
    /// key, or moved to another row), or a database failure.
    pub async fn provider_credentials(
        &self,
        provider: &AuthProvider,
    ) -> Result<ProviderCredentials, IdentityError> {
        if provider.kind != ProviderKind::Oidc {
            return Err(IdentityError::Invalid("only an OIDC provider has a client"));
        }
        if provider.kind == ProviderKind::MagicLink {
            return Err(IdentityError::Invalid("the email link has no client"));
        }
        if provider.credential_source == CredentialSource::Config {
            let google = &self.config().google;
            if !google.enabled() {
                return Err(IdentityError::ServiceUnavailable("provider_not_configured"));
            }
            return Ok(ProviderCredentials {
                issuer_url: google.issuer_url.as_str().to_owned(),
                client_id: google.client_id.clone(),
                client_secret: Some(Secret::new(google.client_secret.expose())),
                scopes: provider.scopes.clone(),
            });
        }
        let (Some(id), Some(issuer_url), Some(client_id)) = (
            provider.id,
            provider.issuer_url.clone(),
            provider.client_id.clone(),
        ) else {
            return Err(IdentityError::Internal("a database provider without a row"));
        };
        let cx = self.system_cx();
        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        let sealed = sqlx::query(
            "SELECT ciphertext, nonce FROM identity.auth_provider_secret WHERE provider_id = $1",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        let client_secret = match sealed {
            None => None,
            Some(row) => {
                let ciphertext: Vec<u8> = row.try_get("ciphertext")?;
                let nonce: Vec<u8> = row.try_get("nonce")?;
                Some(
                    self.provider_secrets()
                        .open(id, &provider.slug, &ciphertext, &nonce)?,
                )
            }
        };
        Ok(ProviderCredentials {
            issuer_url,
            client_id,
            client_secret,
            scopes: provider.scopes.clone(),
        })
    }
}

async fn load_rows(tx: &mut Tx) -> Result<Vec<Row>, IdentityError> {
    Ok(sqlx::query_as::<_, Row>(AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM identity.auth_provider p ORDER BY p.display_order, p.slug"
    )))
    .fetch_all(&mut **tx)
    .await?)
}

async fn load_row(tx: &mut Tx, id: Uuid, lock: bool) -> Result<Option<Row>, IdentityError> {
    let suffix = if lock { " FOR UPDATE OF p" } else { "" };
    Ok(sqlx::query_as::<_, Row>(AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM identity.auth_provider p WHERE p.id = $1{suffix}"
    )))
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?)
}

async fn load_row_by_slug(
    tx: &mut Tx,
    slug: &str,
    lock: bool,
) -> Result<Option<Row>, IdentityError> {
    let suffix = if lock { " FOR UPDATE OF p" } else { "" };
    Ok(sqlx::query_as::<_, Row>(AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM identity.auth_provider p WHERE p.slug = $1{suffix}"
    )))
    .bind(slug)
    .fetch_optional(&mut **tx)
    .await?)
}

/// A stale expected revision is a version conflict (the row is locked by the caller).
fn check_revision(row: &Row, expected: Option<Version>) -> Result<(), IdentityError> {
    if let Some(expected) = expected
        && expected.get() != row.revision
    {
        let actual = Version::try_from(row.revision)
            .map_err(|_| IdentityError::Internal("a stored revision is not valid"))?;
        return Err(DbError::VersionConflict(VersionConflict { expected, actual }).into());
    }
    Ok(())
}
