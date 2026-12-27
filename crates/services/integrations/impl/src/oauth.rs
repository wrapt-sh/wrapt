//! The generic OAuth engine (SV3b D2): starting a consent, and completing it from the provider's
//! redirect. Provider-specific parts live behind [`OAuthProvider`]; this module knows state, PKCE,
//! the checks and their reasons.
//!
//! * The `state` is 32 random bytes; only its SHA-256 is stored. The PKCE verifier is 32 random
//!   bytes, sealed like a credential. A state works once: the callback deletes it before it
//!   looks at anything else.
//! * Every failure of the callback is a stable `reason` (never the provider's own text).

use std::time::Duration;

use aws_lc_rs::rand;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use secrecy::{ExposeSecret, SecretString};
use sha2::{Digest, Sha256};
use sqlx::FromRow;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_events::{AuditCategory, AuditDraft, AuditOutcome, audit};
use wrapt_integrations_api::dto::{AuthMode, Connection, ConnectionId, ScopeKind};
use wrapt_integrations_api::sdk::{AuthRequest, ConnectCtx, ConnectorError, TokenSet};
use wrapt_integrations_api::{IntegrationsError, OAuthStart};
use wrapt_privacy_api::{ConsentDraft, ConsentPurpose, ConsentState};

use crate::SCHEMA;
use crate::connections::{OauthConnectError, human};
use crate::crypto::Sealed;
use crate::error::{CoreError, CoreResult};
use crate::events::connection_subject;
use crate::service::Integrations;
use crate::util::plus_secs;

/// How long a started consent may take.
pub const STATE_TTL_SECS: i64 = 10 * 60;

/// How long a revocation at the provider may take before it is given up (best effort).
pub const REVOKE_BUDGET: Duration = Duration::from_secs(5);

/// The associated-data label of the sealed PKCE verifier.
const VERIFIER_LABEL: &str = "harness.integrations.oauth_state";

/// What the provider's redirect carried. Other members are ignored by the caller.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct CallbackParams {
    /// The `state` we issued.
    pub state: Option<String>,
    /// The authorization code.
    pub code: Option<String>,
    /// The provider's `error` code, when the person or the provider ended the flow.
    pub error: Option<String>,
}

impl std::fmt::Debug for CallbackParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CallbackParams")
            .field("state", &self.state.as_ref().map(|_| "[redacted]"))
            .field("code", &self.code.as_ref().map(|_| "[redacted]"))
            .field("error", &self.error.as_ref().map(|_| "[present]"))
            .finish()
    }
}

/// What a consent start may ask for besides the provider's base scopes (ADR-0110 §2).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OAuthOptions {
    /// Optional features (`email`); each adds its scopes to the request. A provider without the
    /// feature refuses the start (`unsupported_feature`).
    pub features: Vec<String>,
    /// The in-app path the callback returns the person to; must pass [`return_to_allowed`].
    pub return_to: Option<String>,
}

/// One requested feature and whether the person granted its scopes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeatureOutcome {
    /// The feature (`email`).
    pub feature: String,
    /// All of the feature's scopes are in the grant.
    pub granted: bool,
}

/// A finished consent: the connection, where to send the person, and what each requested feature
/// came to.
#[derive(Debug, Clone, PartialEq)]
pub struct OAuthCompleted {
    /// The connected (or reconnected) connection.
    pub connection: Connection,
    /// The validated `return_to` stored with the state, when the start had one.
    pub return_to: Option<String>,
    /// One entry per feature the start asked for, in request order.
    pub features: Vec<FeatureOutcome>,
}

/// The screens a consent may return to. Move's DigitalOcean sign-in returns to Settings → Move
/// Wrapt (`/settings/move`) or to the setup wizard that embeds it (`/setup`).
const RETURN_TO_PREFIXES: [&str; 10] = [
    "/settings/connections",
    "/settings/move",
    "/inbox/review",
    "/r/",
    "/crm/",
    "/campaigns/",
    "/review",
    "/welcome",
    "/setup",
    "/admin/runners",
];

/// Whether `path` is an in-app path a consent may return to: it starts with one of
/// [`RETURN_TO_PREFIXES`] (a prefix without a trailing `/` must end there or continue with `/`,
/// `?` or `#`), and has no `//`, backslash, scheme, whitespace or control character, so it can
/// never name another origin.
#[must_use]
pub fn return_to_allowed(path: &str) -> bool {
    if path.len() > 512
        || path.contains("//")
        || path.contains('\\')
        || path.contains(':')
        || path.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return false;
    }
    RETURN_TO_PREFIXES.iter().any(|prefix| {
        path.strip_prefix(prefix).is_some_and(|rest| {
            prefix.ends_with('/') || rest.is_empty() || rest.starts_with(['/', '?', '#'])
        })
    })
}

/// Why a callback did not connect. `reason` is stable and safe to put in a URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OAuthFailure {
    /// `state_invalid`, `state_expired`, `wrong_user`, `access_denied`, `oauth_failed`,
    /// `provider_rejected`, `provider_unavailable`, `scope_missing`, `account_mismatch`,
    /// `connection_revoked`, `integrations_key_missing`, `provider_not_configured`, or
    /// `forbidden` for a caller who may not connect at all.
    pub reason: &'static str,
    /// The provider, once the state is known.
    pub provider: Option<String>,
    /// The scope the flow was started for, once the state is known.
    pub scope: Option<ScopeKind>,
    /// The start's `return_to`, once the state is checked: consumed, live, the caller's own and
    /// for a scope the caller may connect. `None` for an untrusted state (`state_invalid`,
    /// `state_expired`, `wrong_user`), whose `return_to` the caller did not choose now.
    pub return_to: Option<String>,
}

#[derive(FromRow)]
struct StateRow {
    id: Uuid,
    provider: String,
    scope_kind: String,
    user_id: Uuid,
    connection_id: Option<Uuid>,
    verifier_ciphertext: Vec<u8>,
    verifier_nonce: Vec<u8>,
    wrapped_dek: Vec<u8>,
    kms_key_arn: String,
    enc_version: i32,
    created_at: Timestamp,
    expires_at: Timestamp,
    return_to: Option<String>,
    features: Vec<String>,
}

fn random_token() -> CoreResult<String> {
    let mut bytes = [0u8; 32];
    rand::fill(&mut bytes).map_err(|_| CoreError::Invariant("random source".to_owned()))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn hash_of(state: &str) -> Vec<u8> {
    Sha256::digest(state.as_bytes()).to_vec()
}

fn map_exchange_error(error: &ConnectorError) -> &'static str {
    match error {
        ConnectorError::Unauthorized
        | ConnectorError::NotFound
        | ConnectorError::InvalidGrant(_)
        | ConnectorError::Revoked(_)
        | ConnectorError::Permanent { .. } => "provider_rejected",
        _ => "provider_unavailable",
    }
}

impl Integrations {
    /// Starts a consent: stores a single-use state and returns the provider's authorization
    /// URL. For a reconnect, `target` is the caller's own connection.
    ///
    /// # Errors
    /// [`IntegrationsError::Forbidden`] for guests, agents, and members asking for an
    /// organization connection; `UnknownProvider`; `UnsupportedScope`; `ProviderNotConfigured`
    /// (no OAuth endpoints, or no redirect URL bound); `KeyMissing`; `NotFound` for a target that
    /// is not the caller's own connection of that provider.
    pub async fn oauth_start(
        &self,
        cx: &Ctx,
        provider: &str,
        scope: ScopeKind,
        target: Option<ConnectionId>,
    ) -> Result<OAuthStart, IntegrationsError> {
        self.oauth_start_with(cx, provider, scope, target, OAuthOptions::default())
            .await
    }

    /// As [`oauth_start`](Self::oauth_start) with optional features and a `return_to`: the
    /// features' scopes are added to the request, and both are stored with the state for the
    /// callback.
    ///
    /// # Errors
    /// As [`oauth_start`](Self::oauth_start), plus [`IntegrationsError::UnsupportedFeature`] for a
    /// feature the provider does not have and [`IntegrationsError::InvalidReturnTo`] for a
    /// `return_to` off the allow-list.
    pub async fn oauth_start_with(
        &self,
        cx: &Ctx,
        provider: &str,
        scope: ScopeKind,
        target: Option<ConnectionId>,
        options: OAuthOptions,
    ) -> Result<OAuthStart, IntegrationsError> {
        let viewer = human(cx)?;
        if scope == ScopeKind::Org && !viewer.admin {
            return Err(IntegrationsError::Forbidden);
        }
        let connector = self
            .connector(provider)
            .cloned()
            .ok_or(IntegrationsError::UnknownProvider)?;
        let descriptor = self
            .descriptor(provider)
            .cloned()
            .ok_or(IntegrationsError::UnknownProvider)?;
        if !descriptor.scope_kinds.contains(&scope) {
            return Err(IntegrationsError::UnsupportedScope);
        }
        let (Some(oauth), Some(redirect)) = (connector.oauth(), self.0.oauth_redirect.get()) else {
            return Err(IntegrationsError::ProviderNotConfigured);
        };
        if !self.provider_available(provider) {
            return Err(IntegrationsError::ProviderNotConfigured);
        }
        if descriptor.auth_mode != AuthMode::Oauth2 {
            return Err(IntegrationsError::ProviderNotConfigured);
        }
        if let Some(path) = &options.return_to
            && !return_to_allowed(path)
        {
            return Err(IntegrationsError::InvalidReturnTo);
        }
        let mut features: Vec<String> = Vec::new();
        let mut scopes = oauth.scopes();
        for feature in &options.features {
            let extra = oauth
                .feature_scopes(feature)
                .ok_or(IntegrationsError::UnsupportedFeature)?;
            if !features.contains(feature) {
                features.push(feature.clone());
            }
            for scope in extra {
                if !scopes.contains(&scope) {
                    scopes.push(scope);
                }
            }
        }
        if !self.key_configured() {
            return Err(IntegrationsError::KeyMissing);
        }
        if let Some(id) = target {
            let row = self.row(cx, id).await?;
            let own = match scope {
                ScopeKind::User => row.owner_user_id == Some(viewer.user),
                ScopeKind::Org => viewer.admin && row.owner_user_id.is_none(),
            };
            if row.provider != provider || row.scope_kind != scope.as_str() || !own {
                return Err(IntegrationsError::NotFound);
            }
        }

        let state = random_token()?;
        let verifier = random_token()?;
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let id = Uuid::now_v7();
        let sealed = self
            .0
            .credentials
            .seal_aux(VERIFIER_LABEL, id, &verifier)
            .await?;
        let now = self.0.clock.now();
        let expires_at = plus_secs(now, STATE_TTL_SECS);
        let mut tx = Tx::begin(&self.0.db, SCHEMA, cx)
            .await
            .map_err(CoreError::from)?;
        sqlx::query(
            "INSERT INTO integrations.oauth_state (id, state_hash, provider, scope_kind, user_id, \
             connection_id, verifier_ciphertext, verifier_nonce, wrapped_dek, kms_key_arn, \
             enc_version, created_at, expires_at, return_to, features) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)",
        )
        .bind(id)
        .bind(hash_of(&state))
        .bind(provider)
        .bind(scope.as_str())
        .bind(viewer.user)
        .bind(target.map(|t| t.as_uuid()))
        .bind(&sealed.ciphertext)
        .bind(&sealed.nonce)
        .bind(&sealed.wrapped_dek)
        .bind(&sealed.key_ref)
        .bind(sealed.enc_version)
        .bind(now)
        .bind(expires_at)
        .bind(&options.return_to)
        .bind(&features)
        .execute(&mut *tx)
        .await
        .map_err(CoreError::from)?;
        tx.commit().await.map_err(CoreError::from)?;
        let url = oauth.authorize_url(&AuthRequest {
            redirect_uri: redirect.clone(),
            state,
            pkce_challenge: challenge,
            scopes,
            features,
        });
        Ok(OAuthStart {
            authorize_url: url.to_string(),
            expires_at,
        })
    }

    /// Completes a consent from the provider's redirect: consumes the state, exchanges the code,
    /// checks the granted scopes and connects (or reconnects) from the tokens.
    ///
    /// # Errors
    /// An [`OAuthFailure`] with the stable reason.
    pub async fn oauth_complete(
        &self,
        cx: &Ctx,
        params: CallbackParams,
    ) -> Result<Connection, OAuthFailure> {
        self.oauth_complete_with(cx, params)
            .await
            .map(|done| done.connection)
    }

    /// As [`oauth_complete`](Self::oauth_complete), also answering where the person returns to
    /// and whether each requested feature was granted. A granted `email` feature writes the
    /// `mail_send` consent record (ADR-0019 §4) and an audit entry.
    ///
    /// # Errors
    /// An [`OAuthFailure`] with the stable reason.
    pub async fn oauth_complete_with(
        &self,
        cx: &Ctx,
        params: CallbackParams,
    ) -> Result<OAuthCompleted, OAuthFailure> {
        let fail = |reason: &'static str| OAuthFailure {
            reason,
            provider: None,
            scope: None,
            return_to: None,
        };
        let Ok(viewer) = human(cx) else {
            return Err(fail("forbidden"));
        };
        let Some(state) = params.state.as_deref().filter(|s| !s.is_empty()) else {
            return Err(fail("state_invalid"));
        };
        let row = match self.consume_state(cx, state).await {
            Ok(Some(row)) => row,
            Ok(None) => return Err(fail("state_invalid")),
            Err(error) => {
                tracing::warn!(%error, "integrations: consuming an OAuth state failed");
                return Err(fail("oauth_failed"));
            }
        };
        let scope = ScopeKind::parse(&row.scope_kind);
        let failure = |reason: &'static str| OAuthFailure {
            reason,
            provider: Some(row.provider.clone()),
            scope,
            return_to: None,
        };
        let Some(scope) = scope else {
            return Err(failure("state_invalid"));
        };
        if row.expires_at <= self.0.clock.now() {
            return Err(failure("state_expired"));
        }
        if row.user_id != viewer.user {
            return Err(failure("wrong_user"));
        }
        if scope == ScopeKind::Org && !viewer.admin {
            return Err(failure("forbidden"));
        }
        // The state is checked: from here on a failure returns where the consent started, as a
        // success does. The path passed the allow-list at the start and is checked again, so a
        // screen taken off the list while the state was pending is not reached.
        let return_to = row.return_to.clone().filter(|path| return_to_allowed(path));
        let failure = |reason: &'static str| OAuthFailure {
            reason,
            provider: Some(row.provider.clone()),
            scope: Some(scope),
            return_to: return_to.clone(),
        };
        if let Some(error) = &params.error {
            tracing::info!(provider = %row.provider, "integrations: the provider ended the OAuth flow");
            return Err(failure(if error == "access_denied" {
                "access_denied"
            } else {
                "oauth_failed"
            }));
        }
        let Some(code) = params.code.as_deref().filter(|c| !c.is_empty()) else {
            return Err(failure("oauth_failed"));
        };
        let Some(connector) = self.connector(&row.provider).cloned() else {
            return Err(failure("provider_not_configured"));
        };
        let (Some(oauth), Some(redirect)) = (connector.oauth(), self.0.oauth_redirect.get()) else {
            return Err(failure("provider_not_configured"));
        };
        if !self.provider_available(&row.provider) {
            return Err(failure("provider_not_configured"));
        }
        if !self.key_configured() {
            return Err(failure("integrations_key_missing"));
        }
        let sealed = Sealed {
            ciphertext: row.verifier_ciphertext.clone(),
            nonce: row.verifier_nonce.clone(),
            wrapped_dek: row.wrapped_dek.clone(),
            key_ref: row.kms_key_arn.clone(),
            enc_version: row.enc_version,
        };
        let verifier = match self
            .0
            .credentials
            .open_aux(VERIFIER_LABEL, row.id, &sealed, "oauth_exchange")
            .await
        {
            Ok(v) => v,
            Err(error) => {
                tracing::error!(%error, "integrations: opening an OAuth verifier failed");
                return Err(failure("oauth_failed"));
            }
        };

        let ccx = ConnectCtx {
            cx,
            scope_kind: scope,
            gate: self.gate(&row.provider),
            now: self.0.clock.now(),
        };
        let tokens = match oauth
            .exchange(&ccx, code, verifier.expose_secret(), redirect)
            .await
        {
            Ok(tokens) => tokens,
            Err(error) => {
                tracing::info!(provider = %row.provider, %error, "integrations: the code exchange failed");
                return Err(failure(map_exchange_error(&error)));
            }
        };
        let granted = |needed: &String| tokens.scopes.iter().any(|s| s == needed);
        if !oauth.required_scopes().iter().all(granted) {
            self.cleanup_failed_flow(
                &row.provider,
                row.connection_id,
                viewer.user,
                &tokens,
                false,
            )
            .await;
            return Err(failure("scope_missing"));
        }

        let outcomes: Vec<FeatureOutcome> = row
            .features
            .iter()
            .map(|feature| {
                let needed = oauth.feature_scopes(feature).unwrap_or_default();
                FeatureOutcome {
                    feature: feature.clone(),
                    granted: !needed.is_empty() && needed.iter().all(granted),
                }
            })
            .collect();
        let owner = (scope == ScopeKind::User).then_some(viewer.user);
        let connected = self
            .connect_oauth(
                cx,
                &row.provider,
                scope,
                owner,
                row.connection_id,
                &tokens,
                row.created_at,
            )
            .await;
        match connected {
            Ok(id) => {
                if !oauth.keeps_tokens() {
                    // The connection holds no token (the persisted row is committed): end the
                    // grant at the provider, with the access token only.
                    self.revoke_tokens(&row.provider, &tokens).await;
                }
                let connection = self
                    .get(cx, ConnectionId::from_uuid(id))
                    .await
                    .map_err(|_| failure("oauth_failed"))?;
                for outcome in outcomes.iter().filter(|o| o.granted) {
                    let scopes = oauth.feature_scopes(&outcome.feature).unwrap_or_default();
                    self.record_feature_grant(cx, &connection, row.id, &outcome.feature, &scopes)
                        .await;
                }
                Ok(OAuthCompleted {
                    connection,
                    return_to: return_to.clone(),
                    features: outcomes,
                })
            }
            Err(error) => {
                self.cleanup_failed_flow(
                    &row.provider,
                    row.connection_id,
                    viewer.user,
                    &tokens,
                    matches!(error, OauthConnectError::AccountMismatch),
                )
                .await;
                Err(failure(match error {
                    OauthConnectError::Revoked => "connection_revoked",
                    OauthConnectError::NoRefreshToken => "provider_rejected",
                    OauthConnectError::AccountMismatch => "account_mismatch",
                    OauthConnectError::Api(IntegrationsError::ProviderRejected(_)) => {
                        "provider_rejected"
                    }
                    OauthConnectError::Api(IntegrationsError::KeyMissing) => {
                        "integrations_key_missing"
                    }
                    OauthConnectError::Api(_) => "provider_unavailable",
                }))
            }
        }
    }

    /// Records that the person granted a feature's scopes: the ADR-0019 consent event (purpose
    /// `mail_send` for `email`) and a security audit entry with the scope list. The grant is
    /// already stored, so a failure here is logged and never fails the connection.
    async fn record_feature_grant(
        &self,
        cx: &Ctx,
        connection: &Connection,
        flow: Uuid,
        feature: &str,
        scopes: &[String],
    ) {
        if feature != "email" {
            return;
        }
        let user = cx.principal().user_id.as_uuid();
        let granted_at = self.0.clock.now();
        let mut consent_id = None;
        if let Some(privacy) = self.0.privacy.get() {
            let subject = if connection.display_name.contains('@') {
                connection.display_name.to_lowercase()
            } else {
                format!("user:{user}")
            };
            let draft = ConsentDraft {
                subject_ref: subject,
                purpose: ConsentPurpose::MailSend,
                state: ConsentState::Granted,
                source: "integrations.oauth".to_owned(),
                evidence: serde_json::json!({
                    "provider": connection.provider,
                    "connection_id": connection.id.as_uuid().to_string(),
                    "scopes": scopes,
                    "granted_at": granted_at.to_string(),
                }),
                recorded_by: None,
                idempotency_key: Some(format!("integrations:mail_send:{flow}")),
            };
            match privacy.record_consent(&self.system_cx(), draft).await {
                Ok(id) => consent_id = Some(id),
                Err(error) => {
                    tracing::error!(%error, "integrations: the mail_send consent was not recorded");
                }
            }
        } else {
            tracing::warn!(
                "integrations: no privacy service bound; mail_send consent not recorded"
            );
        }
        let mut draft = AuditDraft::new(
            AuditCategory::Security,
            "integrations.mail_send.granted",
            AuditOutcome::Success,
        )
        .details(serde_json::json!({
            "provider": connection.provider,
            "connection_id": connection.id.as_uuid().to_string(),
            // The audit content gate refuses URLs: the scope's short name (`gmail.send`).
            "scopes": scopes
                .iter()
                .map(|s| s.rsplit('/').next().unwrap_or(s))
                .collect::<Vec<_>>(),
            "consent_id": consent_id.map(|id| id.to_string()),
        }));
        if let Ok(subject) = connection_subject(connection.id.as_uuid()) {
            draft = draft.subject(subject.reference, connection.id.as_uuid());
        }
        draft.request_id = Some(cx.request_id());
        let written = async {
            let mut tx = Tx::begin(&self.0.db, SCHEMA, cx)
                .await
                .map_err(|e| e.to_string())?;
            audit::record(&mut tx, draft)
                .await
                .map_err(|e| e.to_string())?;
            tx.commit().await.map_err(|e| e.to_string())
        }
        .await;
        if let Err(error) = written {
            tracing::error!(%error, "integrations: the mail_send audit write failed");
        }
    }

    /// Deletes and returns the state row, so a state works once whatever happens next.
    async fn consume_state(&self, cx: &Ctx, state: &str) -> CoreResult<Option<StateRow>> {
        let mut tx = Tx::begin(&self.0.db, SCHEMA, cx).await?;
        let row = sqlx::query_as::<_, StateRow>(
            "DELETE FROM integrations.oauth_state WHERE state_hash = $1 \
             RETURNING id, provider, scope_kind, user_id, connection_id, verifier_ciphertext, \
             verifier_nonce, wrapped_dek, kms_key_arn, enc_version, created_at, expires_at, \
             return_to, features",
        )
        .bind(hash_of(state))
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(row)
    }

    /// Cleans up the tokens of a flow that failed after the code exchange: revokes them at the
    /// provider, unless revoking would end a grant a working connection still uses. For a
    /// provider whose revocation is grant-wide (Google), that is the case on a reconnect or when
    /// the user holds any live connection of the provider, except when the tokens belong to a
    /// different account (`foreign_account`), which no connection of this user shares (PR
    /// review M1).
    async fn cleanup_failed_flow(
        &self,
        provider: &str,
        target: Option<Uuid>,
        user: Uuid,
        tokens: &TokenSet,
        foreign_account: bool,
    ) {
        let grant_wide = self
            .connector(provider)
            .and_then(|c| c.oauth())
            .is_some_and(wrapt_integrations_api::sdk::OAuthProvider::revoke_is_grant_wide);
        if grant_wide && !foreign_account {
            let live = target.is_some() || self.holds_live_connection(provider, user).await;
            if live {
                tracing::info!(
                    provider,
                    "integrations: not revoking the tokens of a failed flow, the provider's revocation is grant-wide and a connection is live"
                );
                return;
            }
        }
        self.revoke_tokens(provider, tokens).await;
    }

    /// Whether `user` has a connection of `provider` that is not `revoked`. A failed lookup
    /// counts as yes: not revoking is the safe side.
    async fn holds_live_connection(&self, provider: &str, user: Uuid) -> bool {
        let cx = self.system_cx();
        let found: CoreResult<bool> = async {
            let mut tx = Tx::begin(&self.0.db, SCHEMA, &cx).await?;
            let found = sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT 1 FROM integrations.connection \
                 WHERE provider = $1 AND owner_user_id = $2 AND status <> 'revoked')",
            )
            .bind(provider)
            .bind(user)
            .fetch_one(&mut *tx)
            .await?;
            tx.rollback().await?;
            Ok(found)
        }
        .await;
        found.unwrap_or(true)
    }

    /// Revokes the grant `tokens` hold at the provider, best effort: the refresh token when
    /// there is one (it ends the whole grant), else the access token. A provider that keeps no
    /// token (`keeps_tokens() == false`) is revoked with the access token only: its endpoint
    /// takes that one, and the refresh token is dropped here.
    pub(crate) async fn revoke_tokens(&self, provider: &str, tokens: &TokenSet) {
        let keeps = self
            .connector(provider)
            .and_then(|c| c.oauth())
            .is_none_or(wrapt_integrations_api::sdk::OAuthProvider::keeps_tokens);
        let token = match (&tokens.refresh_token, keeps) {
            (Some(refresh), true) => refresh,
            _ => &tokens.access_token,
        };
        self.revoke_at_provider(provider, token).await;
    }

    /// Calls the provider's `revoke` within [`REVOKE_BUDGET`]; a failure is logged, never
    /// returned.
    pub(crate) async fn revoke_at_provider(&self, provider: &str, token: &SecretString) {
        let Some(connector) = self.connector(provider).cloned() else {
            return;
        };
        let Some(oauth) = connector.oauth() else {
            return;
        };
        let gate = self.gate(provider);
        match tokio::time::timeout(REVOKE_BUDGET, oauth.revoke(gate.as_ref(), token)).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::warn!(provider, %error, "integrations: revoking a token at the provider failed");
            }
            Err(_) => {
                tracing::warn!(
                    provider,
                    "integrations: revoking a token at the provider timed out"
                );
            }
        }
    }
}

#[cfg(test)]
mod return_to {
    use super::return_to_allowed;

    #[test]
    fn move_and_the_setup_wizard_are_screens_a_consent_returns_to() {
        for good in [
            "/settings/move",
            "/settings/move?oauth=connected",
            "/settings/move/servers",
            "/settings/move#servers",
            "/setup",
            "/setup?step=where",
            "/setup/local",
            "/setup#where",
        ] {
            assert!(return_to_allowed(good), "{good} should be allowed");
        }
    }

    #[test]
    fn the_new_prefixes_keep_every_guard() {
        for bad in [
            "/setupx",
            "/setup-evil",
            "/settings/movex",
            "/settings/moves",
            "/settings",
            "/settings/",
            "/setup//evil.example",
            "/settings/move//evil.example",
            "/setup/\\evil.example",
            "/setup/https://evil.example",
            "/setup?next=https://evil.example",
            "/setup/ x",
            "/setup\r\nSet-Cookie: a=b",
            "setup",
            "https://evil.example/setup",
        ] {
            assert!(!return_to_allowed(bad), "{bad:?} should be refused");
        }
        let long = format!("/setup/{}", "a".repeat(512));
        assert!(!return_to_allowed(&long), "longer than 512 bytes");
    }
}

#[cfg(test)]
mod legacy_pins {
    /// ADR-0113 keep-list: in-flight OAuth state is verified with this label.
    #[test]
    fn the_oauth_state_label_is_the_pre_rename_text() {
        assert_eq!(super::VERIFIER_LABEL, "harness.integrations.oauth_state");
    }
}
