//! Personal access tokens (plan D9) and the shared token format.
//!
//! Format: `<prefix><43 base62>_<6 base62>` with the prefix `hrn_pat_` for a personal access token,
//! `hrn_agt_` for an agent token (ADR-0012 plan D5) and `hrn_sat_` for a service-account token
//! (AG3 plan D7). The body is 256 random bits; the tail is
//! the CRC-32 of everything before the last underscore (prefix included), so a mistyped, truncated
//! or retagged token is refused before any database read. Only the SHA-256 of the whole token is
//! stored.

use std::fmt;

use serde::Serialize;
use sqlx::{query, query_scalar};
use uuid::Uuid;
use wrapt_authz::require_step_up;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::principal::{PrincipalKind, Scope, ScopeLevel};
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;

use crate::events::IdentityEvent;
use crate::secrets::{plus, random, sha256};
use crate::{Identity, IdentityError, SCHEMA};

/// The prefix of a personal access token.
pub(crate) const PAT_PREFIX: &str = "hrn_pat_";
/// The prefix of an agent token.
pub(crate) const AGENT_PREFIX: &str = "hrn_agt_";
/// The prefix of a service-account token.
pub(crate) const SERVICE_ACCOUNT_PREFIX: &str = "hrn_sat_";
/// The prefix of a service-tier plugin token (PL8, ADR-0115). Resolved on the public listener
/// only; the sandbox listener refuses it, as it refuses every human credential.
pub(crate) const PLUGIN_PREFIX: &str = "hrn_plg_";
/// The module of the internal sandbox API's permission; it belongs to a service account alone.
pub(crate) const SANDBOX_MODULE: &str = "sandbox";

/// The Directory's module: only a plugin account holds its scopes (ADR-0126).
pub(crate) const DIRECTORY_MODULE: &str = "directory";

/// Whether `module` is a module no preset, consent list or token of a person or an agent may
/// name: `sandbox` (a service-account scope) and `directory` (a plugin account's).
pub(crate) fn is_unlisted_module(module: &str) -> bool {
    module == SANDBOX_MODULE || module == DIRECTORY_MODULE
}
const BODY_LEN: usize = 43;
const SUM_LEN: usize = 6;
const ALPHABET: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

const DEFAULT_EXPIRY_DAYS: u16 = 90;
const MAX_EXPIRY_DAYS: u16 = 365;
const NAME_MAX: usize = 100;
const DAY: i64 = 86_400;

/// The 256 bits of `bytes` as exactly 43 base62 characters, left-padded with `0`.
fn base62_body(bytes: [u8; 32]) -> [u8; BODY_LEN] {
    let mut n = bytes;
    let mut out = [ALPHABET[0]; BODY_LEN];
    for slot in out.iter_mut().rev() {
        let mut rem = 0u32;
        for byte in &mut n {
            let cur = (rem << 8) | u32::from(*byte);
            *byte = u8::try_from(cur / 62).unwrap_or_default();
            rem = cur % 62;
        }
        *slot = ALPHABET[usize::try_from(rem).unwrap_or_default()];
    }
    out
}

/// The CRC-32 of `covered` as exactly 6 base62 characters, left-padded with `0`.
fn checksum(covered: &str) -> [u8; SUM_LEN] {
    let mut n = u64::from(crc32fast::hash(covered.as_bytes()));
    let mut out = [ALPHABET[0]; SUM_LEN];
    for slot in out.iter_mut().rev() {
        *slot = ALPHABET[usize::try_from(n % 62).unwrap_or_default()];
        n /= 62;
    }
    out
}

pub(crate) fn assemble(prefix: &str, body: [u8; 32]) -> String {
    let body = base62_body(body);
    let mut token = String::with_capacity(prefix.len() + BODY_LEN + 1 + SUM_LEN);
    token.push_str(prefix);
    token.extend(body.iter().map(|b| char::from(*b)));
    let sum = checksum(&token);
    token.push('_');
    token.extend(sum.iter().map(|b| char::from(*b)));
    token
}

/// A new token with `prefix` from the operating system's CSPRNG.
fn generate(prefix: &str) -> String {
    match random::<32>() {
        Ok(bytes) => assemble(prefix, bytes),
        Err(_) => unreachable!("the operating system's random source failed"),
    }
}

/// A new personal access token from the operating system's CSPRNG.
///
/// # Panics
/// Only when the operating system's random source fails.
#[must_use]
pub fn generate_pat() -> String {
    generate(PAT_PREFIX)
}

/// A new agent token (`hrn_agt_`) from the operating system's CSPRNG.
///
/// # Panics
/// Only when the operating system's random source fails.
#[must_use]
pub fn generate_agent_token() -> String {
    generate(AGENT_PREFIX)
}

/// A new service-account token (`hrn_sat_`) from the operating system's CSPRNG.
///
/// # Panics
/// Only when the operating system's random source fails.
#[must_use]
pub fn generate_service_account_token() -> String {
    generate(SERVICE_ACCOUNT_PREFIX)
}

/// Whether `token` has `prefix`, the shape and the checksum of a token. No database read.
fn is_well_formed(prefix: &str, token: &str) -> bool {
    if token.len() != prefix.len() + BODY_LEN + 1 + SUM_LEN
        || !token.is_ascii()
        || !token.starts_with(prefix)
    {
        return false;
    }
    let split = prefix.len() + BODY_LEN;
    let (covered, rest) = token.split_at(split);
    let Some(sum) = rest.strip_prefix('_') else {
        return false;
    };
    covered[prefix.len()..]
        .bytes()
        .chain(sum.bytes())
        .all(|b| b.is_ascii_alphanumeric())
        && sum.as_bytes() == checksum(covered)
}

/// Whether `token` has the shape and the checksum of a personal access token. No database read.
#[must_use]
pub fn pat_is_well_formed(token: &str) -> bool {
    is_well_formed(PAT_PREFIX, token)
}

/// Whether `token` has the shape and the checksum of an agent token. No database read.
#[must_use]
pub fn agent_token_is_well_formed(token: &str) -> bool {
    is_well_formed(AGENT_PREFIX, token)
}

/// Whether `token` has the shape and the checksum of a service-account token. No database read.
#[must_use]
pub fn service_account_token_is_well_formed(token: &str) -> bool {
    is_well_formed(SERVICE_ACCOUNT_PREFIX, token)
}

/// Whether `token` has the shape and the checksum of a service-tier plugin token. No database
/// read.
#[must_use]
pub fn plugin_token_is_well_formed(token: &str) -> bool {
    is_well_formed(PLUGIN_PREFIX, token)
}

/// The hash a token is stored and cached under.
pub(crate) fn pat_hash(token: &str) -> [u8; 32] {
    sha256(token.as_bytes())
}

/// What `create` takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatePat {
    /// A label, 1 to 100 characters.
    pub name: String,
    /// The scopes; `None` means every module at `read` and `write` (the `cli` preset).
    pub scopes: Option<Vec<Scope>>,
    /// Days until expiry; `None` means 90, at most 365.
    pub expires_in_days: Option<u16>,
}

/// A new token. The token itself is shown once and never stored.
#[derive(Clone, PartialEq, Eq)]
pub struct CreatedPat {
    /// The token's id.
    pub id: Uuid,
    /// The secret.
    pub token: String,
    /// The label.
    pub name: String,
    /// The scopes.
    pub scopes: Vec<Scope>,
    /// When it expires.
    pub expires_at: Timestamp,
}

impl fmt::Debug for CreatedPat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreatedPat")
            .field("id", &self.id)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// A token as listed: metadata only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PatSummary {
    /// The token's id.
    pub id: Uuid,
    /// The label.
    pub name: String,
    /// The scopes.
    pub scopes: Vec<Scope>,
    /// When it was created.
    pub created_at: Timestamp,
    /// When it expires.
    pub expires_at: Timestamp,
    /// When it was last used.
    pub last_used_at: Option<Timestamp>,
}

/// The default scopes: every one of `modules` (`Identity::offered_modules`) at `read` and
/// `write`, nothing else.
fn default_scopes(modules: &[&str]) -> Vec<Scope> {
    modules
        .iter()
        .filter_map(|m| m.parse().ok())
        .flat_map(|module| {
            [ScopeLevel::Read, ScopeLevel::Write]
                .into_iter()
                .map(move |level| Scope::Module { module, level })
        })
        .collect()
}

/// The scopes every human-owned personal access token holds without storing them: `plugins:read`,
/// once the plugins module is registered (ADR-0115 A3, narrowed). They are granted when the
/// principal is built and never persisted, so a binary that does not register the module (the
/// previous release, after a rollback) still parses every stored scope list. Agents, sandbox
/// tokens and service accounts never get it (least privilege); a plugin module's write or admin
/// level is never implicit.
pub(crate) fn implicit_scopes() -> Vec<Scope> {
    wrapt_core::principal::registered_plugin_modules()
        .into_iter()
        .filter(|m| *m == "plugins")
        .filter_map(|m| m.parse().ok())
        .map(|module| Scope::Module {
            module,
            level: ScopeLevel::Read,
        })
        .collect()
}

/// The read half of [`default_scopes`]: every module but `sandbox` at `read`, nothing else (no
/// write level, no admin, no data-class additions). The desktop shell's background token (OS3g).
fn read_only_scopes(modules: &[&str]) -> Vec<Scope> {
    default_scopes(modules)
        .into_iter()
        .filter(|s| {
            matches!(
                s,
                Scope::Module {
                    level: ScopeLevel::Read,
                    ..
                }
            )
        })
        .collect()
}

/// Refuses a scope list that names the `directory` module. R1 of the Directory move parses such
/// a scope but never writes one: the release before it cannot read a stored scope list that
/// names it, and a rollback must find every stored list readable (DR5a).
pub(crate) fn refuse_directory_scopes(scopes: &[Scope]) -> Result<(), IdentityError> {
    if scopes
        .iter()
        .any(|s| matches!(s, Scope::Module { module, .. } if module.as_str() == DIRECTORY_MODULE))
    {
        return Err(IdentityError::Invalid(
            "directory scopes cannot be granted yet",
        ));
    }
    Ok(())
}

/// Whether `scope` is on the `sandbox` module.
pub(crate) fn is_sandbox_scope(scope: &Scope) -> bool {
    matches!(scope, Scope::Module { module, .. } if module.as_str() == SANDBOX_MODULE)
}

pub(crate) fn parse_scopes(stored: &[String]) -> Result<Vec<Scope>, IdentityError> {
    stored
        .iter()
        .map(|s| {
            s.parse()
                .map_err(|_| IdentityError::Internal("unknown scope in the database"))
        })
        .collect()
}

impl Identity {
    /// The caller's personal access tokens.
    #[must_use]
    pub fn tokens(&self) -> Tokens<'_> {
        Tokens { identity: self }
    }
}

/// The token service functions.
#[derive(Debug, Clone, Copy)]
pub struct Tokens<'a> {
    identity: &'a Identity,
}

/// The session a token is created from, which must still be live when the token lands.
#[derive(Clone, Copy)]
enum Origin {
    /// A session known by its id (the approving session of a CLI or desktop login).
    Session(Uuid),
    /// The session of a request, known by the sign-in time its principal carries. A principal
    /// with no session row (a test context) is not checked; one whose session rows are all
    /// revoked is refused.
    AuthTime(Timestamp),
}

/// Inserts a token for `user` in `tx` with its event and returns it. Sorts and de-duplicates
/// `scopes`.
#[allow(clippy::too_many_arguments)]
async fn insert_pat(
    identity: &Identity,
    tx: &mut Tx,
    user: UserId,
    name: String,
    mut scopes: Vec<Scope>,
    days: u16,
    now: Timestamp,
    origin: Origin,
) -> Result<CreatedPat, IdentityError> {
    scopes.sort();
    scopes.dedup();
    let token = assemble(PAT_PREFIX, random::<32>()?);
    let token_hash = pat_hash(&token);
    let id = Uuid::now_v7();
    let expires_at = plus(now, i64::from(days) * DAY);
    let stored: Vec<String> = scopes.iter().map(ToString::to_string).collect();
    // The principal was resolved before this transaction. Lock the user's row (it conflicts
    // with the lock a suspension or deactivation holds while it revokes the user's
    // credentials, and not with foreign-key checks) and check the user is still active, so a
    // token can never land after the revocation that should have covered it.
    let state: Option<(String, bool, String, bool)> = sqlx::query_as(
        r#"SELECT status, is_system, role, onboarded_at IS NULL FROM identity."user"
           WHERE id = $1 FOR SHARE"#,
    )
    .bind(user.as_uuid())
    .fetch_optional(&mut **tx)
    .await?;
    match state {
        Some((status, false, role, not_onboarded)) if status == "active" => {
            // No credential is issued to a person the first-run gate still holds (ADR-0109 §4).
            if not_onboarded && matches!(role.as_str(), "admin" | "member") {
                return Err(IdentityError::OnboardingRequired);
            }
        }
        _ => return Err(IdentityError::Unauthenticated),
    }
    // A password change or reset holds this row `FOR NO KEY UPDATE` while it revokes the
    // person's sessions and tokens, so from here on the session is either live for good (the
    // revocation will see this token) or already revoked (and no token lands).
    let revoked: bool = match origin {
        Origin::Session(id) => {
            sqlx::query_scalar(
                "SELECT NOT EXISTS (SELECT 1 FROM identity.session \
             WHERE id = $1 AND user_id = $2 AND revoked_at IS NULL)",
            )
            .bind(id)
            .bind(user.as_uuid())
            .fetch_one(&mut **tx)
            .await?
        }
        Origin::AuthTime(at) => {
            sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM identity.session \
                            WHERE user_id = $1 AND auth_time = $2 AND revoked_at IS NOT NULL) \
                AND NOT EXISTS (SELECT 1 FROM identity.session \
                                WHERE user_id = $1 AND auth_time = $2 AND revoked_at IS NULL)",
            )
            .bind(user.as_uuid())
            .bind(at)
            .fetch_one(&mut **tx)
            .await?
        }
    };
    if revoked {
        return Err(IdentityError::Unauthenticated);
    }
    query!(
        r#"INSERT INTO identity.pat (id, user_id, name, token_hash, scopes, created_at, expires_at)
           VALUES ($1, $2, $3, $4, $5, $6, $7)"#,
        id,
        user.as_uuid(),
        name,
        token_hash.as_slice(),
        &stored,
        now,
        expires_at
    )
    .execute(&mut **tx)
    .await?;
    identity
        .sink()
        .record(
            tx,
            IdentityEvent::PatCreated {
                user_id: user,
                token_id: id,
            },
        )
        .await?;
    Ok(CreatedPat {
        id,
        token,
        name,
        scopes,
        expires_at,
    })
}

struct PatRow {
    id: Uuid,
    name: String,
    scopes: Vec<String>,
    created_at: Timestamp,
    expires_at: Timestamp,
    last_used_at: Option<Timestamp>,
}

impl Tokens<'_> {
    /// Creates a token for the caller. Needs a browser session that signed in within 15 minutes
    /// (so a PAT can never create one). Scopes only narrow what the user's role allows, so any
    /// valid scope is accepted.
    ///
    /// # Errors
    /// [`IdentityError::Authz`] (`step_up_required`), [`IdentityError::Invalid`] for a bad name,
    /// no scopes or an expiry outside 1 to 365 days; a database failure.
    #[tracing::instrument(skip_all)]
    pub async fn create(&self, cx: &Ctx, request: CreatePat) -> Result<CreatedPat, IdentityError> {
        let identity = self.identity;
        require_step_up(cx.principal(), cx.now())?;
        let name = request.name.trim().to_owned();
        if name.is_empty() || name.chars().count() > NAME_MAX {
            return Err(IdentityError::Invalid(
                "the name must be between 1 and 100 characters",
            ));
        }
        let days = request.expires_in_days.unwrap_or(DEFAULT_EXPIRY_DAYS);
        if days == 0 || days > MAX_EXPIRY_DAYS {
            return Err(IdentityError::Invalid(
                "the expiry must be between 1 and 365 days",
            ));
        }
        let scopes = request
            .scopes
            .unwrap_or_else(|| default_scopes(&identity.offered_modules()));
        if scopes.is_empty() {
            return Err(IdentityError::Invalid("a token needs at least one scope"));
        }
        if scopes.iter().any(is_sandbox_scope) {
            return Err(IdentityError::Invalid(
                "sandbox scopes belong to service accounts, not tokens",
            ));
        }
        refuse_directory_scopes(&scopes)?;
        let user = cx.principal().user_id;
        let mut tx = Tx::begin(identity.db(), SCHEMA, cx).await?;
        let origin = cx
            .principal()
            .auth_time
            .map(Origin::AuthTime)
            .ok_or(IdentityError::Unauthenticated)?;
        let created = insert_pat(
            identity,
            &mut tx,
            user,
            name,
            scopes,
            days,
            cx.now(),
            origin,
        )
        .await?;
        tx.commit().await?;
        Ok(created)
    }

    /// Creates the `Wrapt CLI` token of a completed CLI login inside the caller's transaction:
    /// the `cli` preset scopes (every module at `read` and `write`), 90 days. The step-up the
    /// token endpoint would need happened at consent, so there is none here; the caller has
    /// checked the code, the approving session and the user, and this checks the user is still
    /// active under a lock. The caller commits.
    ///
    /// # Errors
    /// [`IdentityError::Unauthenticated`] when the user is not active; a database failure.
    pub(crate) async fn create_for_cli_login(
        &self,
        tx: &mut Tx,
        user: UserId,
        name: &str,
        session: Uuid,
        now: Timestamp,
    ) -> Result<CreatedPat, IdentityError> {
        insert_pat(
            self.identity,
            tx,
            user,
            name.to_owned(),
            default_scopes(&self.identity.offered_modules()),
            DEFAULT_EXPIRY_DAYS,
            now,
            Origin::Session(session),
        )
        .await
    }

    /// Creates the `Wrapt Desktop` token of a completed desktop sign-in inside the caller's
    /// transaction: the read-only preset (every module but `sandbox` at `read`, nothing else),
    /// 90 days. Like [`create_for_cli_login`](Self::create_for_cli_login) there is no step-up
    /// here: the code's approval needed it. The caller has checked the code, the approving
    /// session and the user; this checks the user is still active under a lock. The caller
    /// commits.
    ///
    /// # Errors
    /// [`IdentityError::Unauthenticated`] when the user is not active;
    /// [`IdentityError::OnboardingRequired`] while the first-run gate holds them; a database
    /// failure.
    pub(crate) async fn create_for_desktop_login(
        &self,
        tx: &mut Tx,
        user: UserId,
        name: &str,
        session: Uuid,
        now: Timestamp,
    ) -> Result<CreatedPat, IdentityError> {
        insert_pat(
            self.identity,
            tx,
            user,
            name.to_owned(),
            read_only_scopes(&self.identity.offered_modules()),
            DEFAULT_EXPIRY_DAYS,
            now,
            Origin::Session(session),
        )
        .await
    }

    /// The caller's tokens that are not revoked, newest first. Metadata only.
    ///
    /// # Errors
    /// A database failure.
    #[tracing::instrument(skip_all)]
    pub async fn list_mine(&self, cx: &Ctx) -> Result<Vec<PatSummary>, IdentityError> {
        let mut tx = Tx::begin(self.identity.db(), SCHEMA, cx).await?;
        let rows = sqlx::query_as!(
            PatRow,
            r#"SELECT id, name, scopes, created_at, expires_at, last_used_at
               FROM identity.pat WHERE user_id = $1 AND revoked_at IS NULL
               ORDER BY created_at DESC, id"#,
            cx.principal().user_id.as_uuid()
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        rows.into_iter()
            .map(|r| {
                Ok(PatSummary {
                    id: r.id,
                    name: r.name,
                    scopes: parse_scopes(&r.scopes)?,
                    created_at: r.created_at,
                    expires_at: r.expires_at,
                    last_used_at: r.last_used_at,
                })
            })
            .collect()
    }

    /// Revokes one of the caller's tokens. Needs step-up. Revoking a revoked token is a no-op;
    /// another user's token is `not_found`.
    ///
    /// # Errors
    /// [`IdentityError::Authz`] (`step_up_required`), [`IdentityError::NotFound`] or a database
    /// failure.
    #[tracing::instrument(skip_all, fields(token_id = %id))]
    pub async fn revoke_mine(&self, cx: &Ctx, id: Uuid) -> Result<(), IdentityError> {
        let identity = self.identity;
        require_step_up(cx.principal(), cx.now())?;
        let me: UserId = cx.principal().user_id;
        let mut tx = Tx::begin(identity.db(), SCHEMA, cx).await?;
        let revoked = query_scalar!(
            r#"UPDATE identity.pat SET revoked_at = $3
               WHERE id = $1 AND user_id = $2 AND revoked_at IS NULL RETURNING id"#,
            id,
            me.as_uuid(),
            cx.now()
        )
        .fetch_optional(&mut *tx)
        .await?;
        if revoked.is_none() {
            let exists = query_scalar!(
                r#"SELECT EXISTS (SELECT 1 FROM identity.pat WHERE id = $1 AND user_id = $2) AS "exists!""#,
                id,
                me.as_uuid()
            )
            .fetch_one(&mut *tx)
            .await?;
            tx.rollback().await?;
            return if exists {
                Ok(())
            } else {
                Err(IdentityError::NotFound)
            };
        }
        identity
            .sink()
            .record(
                &mut tx,
                IdentityEvent::PatRevoked {
                    user_id: me,
                    token_id: id,
                    reason: "revoked".to_owned(),
                },
            )
            .await?;
        tx.commit().await?;
        identity.evict_user(me);
        Ok(())
    }

    /// Revokes the token that authenticated the caller (`token_id` is the credential's id). Only a
    /// personal access token may do this, and it needs no step-up: it only removes the credential's
    /// own power. Revoking a revoked token is a no-op (the authenticator refuses a revoked token
    /// first, so a second call from the same token is `401`).
    ///
    /// # Errors
    /// [`IdentityError::Forbidden`] when the caller is not a personal access token;
    /// [`IdentityError::NotFound`] when the token is not the caller's; a database failure.
    #[tracing::instrument(skip_all, fields(token_id = %token_id))]
    pub async fn revoke_current(&self, cx: &Ctx, token_id: Uuid) -> Result<(), IdentityError> {
        let identity = self.identity;
        if cx.principal().kind != PrincipalKind::Pat {
            return Err(IdentityError::Forbidden(
                "only a personal access token revokes itself",
            ));
        }
        let me: UserId = cx.principal().user_id;
        let mut tx = Tx::begin(identity.db(), SCHEMA, cx).await?;
        let revoked = query_scalar!(
            r#"UPDATE identity.pat SET revoked_at = $3
               WHERE id = $1 AND user_id = $2 AND revoked_at IS NULL RETURNING id"#,
            token_id,
            me.as_uuid(),
            cx.now()
        )
        .fetch_optional(&mut *tx)
        .await?;
        if revoked.is_none() {
            tx.rollback().await?;
            return Err(IdentityError::NotFound);
        }
        identity
            .sink()
            .record(
                &mut tx,
                IdentityEvent::PatRevoked {
                    user_id: me,
                    token_id,
                    reason: "self_revoked".to_owned(),
                },
            )
            .await?;
        tx.commit().await?;
        identity.evict_user(me);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use wrapt_core::principal::MODULES;

    use super::*;

    /// A binary built before the plugins service never registers `plugins`, so it cannot parse a
    /// stored `plugins:*` scope: no preset may persist one (PL1b, N-1 rollback).
    #[test]
    fn the_presets_never_carry_a_plugin_module_scope() {
        wrapt_core::principal::register_plugin_module("plugins").unwrap();
        let modules: Vec<&str> = MODULES
            .iter()
            .copied()
            .filter(|m| !is_unlisted_module(m))
            .collect();
        for scopes in [default_scopes(&modules), read_only_scopes(&modules)] {
            let stored: Vec<String> = scopes.iter().map(ToString::to_string).collect();
            assert!(
                stored.iter().all(|s| !s.starts_with("plugins:")),
                "{stored:?}"
            );
            assert!(stored.iter().all(|s| {
                let (module, _) = s.split_once(':').unwrap_or((s, ""));
                MODULES.contains(&module)
            }));
        }
    }

    #[test]
    fn plugins_read_is_implicit_for_pats_once_the_module_is_registered() {
        wrapt_core::principal::register_plugin_module("plugins").unwrap();
        let implicit: Vec<String> = implicit_scopes().iter().map(ToString::to_string).collect();
        assert_eq!(implicit, ["plugins:read"]);
    }
}
