//! Identity's side of the privacy handler (ADR-0019, SV7 G4): find, export and erase what
//! identity holds about staff users. Plain functions; the composition root wraps them into the
//! C15 handler (platform crates do not depend on the privacy contract).
//!
//! Erasure never deletes a user row (user ids are foreign keys everywhere): the user is
//! deactivated through the status path as the system, then the row is pseudonymized.

use serde_json::Value;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::privacy::{
    Done, DoneKind, ExportedRow, ExportedSection, Found, PrivacyFailure, RedactText, count,
};
use wrapt_db::Tx;

use crate::{Identity, IdentityError, SCHEMA};

const USER: &str = "identity.user";
const SESSION: &str = "identity.session";
const PAT: &str = "identity.pat";
const GRANT: &str = "identity.grant";
const MEMBER: &str = "identity.group_member";
const AGENT_GRANT: &str = "identity.agent_grant";
const CLI_LOGIN: &str = "identity.cli_login";
const DESKTOP_LOGIN: &str = "identity.desktop_login";
const INVITE: &str = "identity.invite";
const PLUGIN_PREFS: &str = "identity.plugin_prefs";
const CREDENTIAL: &str = "identity.credential";
const PASSWORD_RESET: &str = "identity.password_reset";
const MAGIC_LINK: &str = "identity.magic_link";
const USER_IDENTITY: &str = "identity.user_identity";
const LINK_LOGIN: &str = "identity.link_login";
const SIGNUP_REQUEST: &str = "identity.signup_request";
const PASSKEY: &str = "identity.passkey";
const PASSKEY_CHALLENGE: &str = "identity.passkey_challenge";
/// The retention rule that deletes `pending` and `denied` sign-up requests (OS6d, ADR-0019).
pub const SIGNUP_RULE: &str = "identity.signup_request";
/// The retention rule that deletes unredeemed invites (ADR-0109 §8, ADR-0019).
pub const INVITE_RULE: &str = "identity.invite_unredeemed";

fn db(e: &dyn std::fmt::Display) -> PrivacyFailure {
    PrivacyFailure::unavailable(e)
}

/// The text a pseudonymized user's email takes.
#[must_use]
pub fn erased_email(id: Uuid) -> String {
    format!("erased+{id}@erased.invalid")
}

/// The handle a pseudonymized user takes: `@erased-` and the last 12 hex digits of the id (the
/// random part of a UUIDv7, so two users erased in the same millisecond still differ).
#[must_use]
pub fn erased_handle(id: Uuid) -> String {
    let hex = id.simple().to_string();
    format!("@erased-{}", &hex[hex.len() - 12..])
}

/// The addresses of the users `ids` (before any pseudonymization) and the subject `emails`.
async fn emails_of(
    tx: &mut Tx,
    ids: &[Uuid],
    emails: &[String],
) -> Result<Vec<String>, PrivacyFailure> {
    let mut all: Vec<String> =
        sqlx::query_scalar(r#"SELECT email FROM identity."user" WHERE id = ANY($1)"#)
            .bind(ids)
            .fetch_all(&mut **tx)
            .await
            .map_err(|e| db(&e))?;
    all.extend(emails.iter().cloned());
    all.sort();
    all.dedup();
    Ok(all)
}

/// The SHA-256 of each address (lowercase), as the request table stores them.
fn email_hashes(emails: &[String]) -> Vec<Vec<u8>> {
    emails
        .iter()
        .map(|e| crate::secrets::sha256(e.trim().to_lowercase().as_bytes()).to_vec())
        .collect()
}

impl Identity {
    async fn privacy_tx(&self) -> Result<Tx, PrivacyFailure> {
        let cx = self.system_cx();
        Tx::begin(self.db(), SCHEMA, &cx).await.map_err(|e| db(&e))
    }

    /// The ids of the users named by `user_ids` or by `emails`.
    async fn privacy_user_ids(
        tx: &mut Tx,
        user_ids: &[Uuid],
        emails: &[String],
    ) -> Result<Vec<Uuid>, PrivacyFailure> {
        let ids: Vec<Uuid> = sqlx::query_scalar(
            r#"SELECT id FROM identity."user" WHERE id = ANY($1) OR email = ANY($2) ORDER BY id"#,
        )
        .bind(user_ids)
        .bind(emails)
        .fetch_all(&mut **tx)
        .await
        .map_err(|e| db(&e))?;
        Ok(ids)
    }

    /// What identity holds about the users named by `user_ids` and `emails`, by store.
    ///
    /// # Errors
    /// [`PrivacyFailure::Unavailable`] on a database failure.
    pub async fn privacy_find(
        &self,
        user_ids: &[Uuid],
        emails: &[String],
    ) -> Result<Vec<Found>, PrivacyFailure> {
        let mut tx = self.privacy_tx().await?;
        let ids = Self::privacy_user_ids(&mut tx, user_ids, emails).await?;
        let all_emails = emails_of(&mut tx, &ids, emails).await?;
        let counts: (i64, i64, i64, i64, i64, i64, i64, i64, i64, i64, i64, i64) = sqlx::query_as(
            r#"SELECT
                 (SELECT count(*) FROM identity.session WHERE user_id = ANY($1)),
                 (SELECT count(*) FROM identity.pat WHERE user_id = ANY($1)),
                 (SELECT count(*) FROM identity."grant"
                   WHERE (principal_kind = 'user' AND principal_id = ANY($1))
                      OR granted_by = ANY($1) OR revoked_by = ANY($1)),
                 (SELECT count(*) FROM identity.group_member WHERE user_id = ANY($1)),
                 (SELECT count(*) FROM identity.agent_grant WHERE on_behalf_of = ANY($1)),
                 (SELECT count(*) FROM identity.cli_login WHERE user_id = ANY($1)),
                 (SELECT count(*) FROM identity.desktop_login WHERE user_id = ANY($1)),
                 (SELECT count(*) FROM identity.invite
                   WHERE redeemed_user_id = ANY($1) OR email = ANY($2)),
                 (SELECT count(*) FROM identity.plugin_prefs WHERE user_id = ANY($1)),
                 (SELECT count(*) FROM identity.user_identity WHERE user_id = ANY($1)),
                 (SELECT count(*) FROM identity.passkey WHERE user_id = ANY($1)),
                 (SELECT count(*) FROM identity.passkey_challenge WHERE user_id = ANY($1))"#,
        )
        .bind(&ids)
        .bind(&all_emails)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| db(&e))?;
        // A request is found by the address (hash) or, once approved, by the user it created.
        let requests: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM identity.signup_request
             WHERE user_id = ANY($1) OR email_hash = ANY($2)",
        )
        .bind(&ids)
        .bind(email_hashes(&all_emails))
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| db(&e))?;
        let links: i64 =
            sqlx::query_scalar("SELECT count(*) FROM identity.link_login WHERE user_id = ANY($1)")
                .bind(&ids)
                .fetch_one(&mut *tx)
                .await
                .map_err(|e| db(&e))?;
        tx.rollback().await.map_err(|e| db(&e))?;
        let mut out = vec![Found::new(
            USER,
            "account",
            count(i64::try_from(ids.len()).unwrap_or(0)),
        )];
        out.push(Found::new(SESSION, "user", count(counts.0)));
        out.push(Found::new(PAT, "user", count(counts.1)));
        out.push(Found::new(GRANT, "user", count(counts.2)));
        out.push(Found::new(MEMBER, "user", count(counts.3)));
        out.push(Found::new(AGENT_GRANT, "on_behalf_of", count(counts.4)));
        out.push(Found::new(CLI_LOGIN, "user", count(counts.5)));
        out.push(Found::new(DESKTOP_LOGIN, "user", count(counts.6)));
        out.push(Found::new(INVITE, "email", count(counts.7)));
        out.push(Found::new(PLUGIN_PREFS, "user", count(counts.8)));
        out.push(Found::new(USER_IDENTITY, "user", count(counts.9)));
        out.push(Found::new(LINK_LOGIN, "user", count(links)));
        out.push(Found::new(PASSKEY, "user", count(counts.10)));
        out.push(Found::new(PASSKEY_CHALLENGE, "user", count(counts.11)));
        out.push(Found::new(SIGNUP_REQUEST, "email", count(requests)));
        out.retain(|f| f.count > 0);
        Ok(out)
    }

    /// The subject's profile, sessions, token names and dates (never hashes), grants, group
    /// memberships and agent grants, as personal rows (no entity ACL).
    ///
    /// # Errors
    /// [`PrivacyFailure::Unavailable`] on a database failure.
    pub async fn privacy_export(
        &self,
        user_ids: &[Uuid],
        emails: &[String],
    ) -> Result<Vec<ExportedSection>, PrivacyFailure> {
        let mut tx = self.privacy_tx().await?;
        let ids = Self::privacy_user_ids(&mut tx, user_ids, emails).await?;
        let queries: [(&'static str, &str); 12] = [
            (
                USER,
                r#"SELECT jsonb_build_object('email', email, 'handle', handle,
                       'display_name', display_name, 'timezone', timezone, 'role', role,
                       'status', status, 'created_at', created_at, 'last_login_at', last_login_at)
                   FROM identity."user" WHERE id = ANY($1) ORDER BY created_at, id"#,
            ),
            (
                SESSION,
                r#"SELECT jsonb_build_object('created_at', created_at, 'last_seen_at', last_seen_at,
                       'revoked_at', revoked_at, 'ip', host(ip), 'user_agent', user_agent)
                   FROM identity.session WHERE user_id = ANY($1) ORDER BY created_at, id"#,
            ),
            (
                PAT,
                r#"SELECT jsonb_build_object('name', name, 'created_at', created_at,
                       'expires_at', expires_at, 'last_used_at', last_used_at,
                       'revoked_at', revoked_at)
                   FROM identity.pat WHERE user_id = ANY($1) ORDER BY created_at, id"#,
            ),
            (
                GRANT,
                r#"SELECT jsonb_build_object('data_class', data_class, 'reason', reason,
                       'granted_at', granted_at, 'expires_at', expires_at,
                       'revoked_at', revoked_at)
                   FROM identity."grant"
                   WHERE (principal_kind = 'user' AND principal_id = ANY($1))
                      OR granted_by = ANY($1) OR revoked_by = ANY($1)
                   ORDER BY granted_at, id"#,
            ),
            (
                MEMBER,
                r#"SELECT jsonb_build_object('group', g.slug, 'name', g.name)
                   FROM identity.group_member m JOIN identity."group" g ON g.id = m.group_id
                   WHERE m.user_id = ANY($1) ORDER BY g.slug"#,
            ),
            (
                AGENT_GRANT,
                r#"SELECT jsonb_build_object('subject', subject_ref, 'scopes', scopes,
                       'created_at', created_at, 'expires_at', expires_at,
                       'revoked_at', revoked_at)
                   FROM identity.agent_grant WHERE on_behalf_of = ANY($1)
                   ORDER BY created_at, id"#,
            ),
            (
                DESKTOP_LOGIN,
                r#"SELECT jsonb_build_object('purpose', purpose, 'created_at', created_at,
                       'expires_at', expires_at, 'used_at', used_at,
                       'ticket_used_at', ticket_used_at)
                   FROM identity.desktop_login WHERE user_id = ANY($1)
                   ORDER BY created_at, code_hash"#,
            ),
            (
                INVITE,
                r#"SELECT jsonb_build_object('email', email, 'role', role, 'created_at', created_at,
                       'expires_at', expires_at, 'redeemed_at', redeemed_at,
                       'revoked_at', revoked_at)
                   FROM identity.invite WHERE redeemed_user_id = ANY($1) OR email = ANY($2)
                   ORDER BY created_at, id"#,
            ),
            (
                PLUGIN_PREFS,
                r#"SELECT jsonb_build_object('plugin_id', plugin_id, 'key', key, 'value', value,
                       'updated_at', updated_at)
                   FROM identity.plugin_prefs WHERE user_id = ANY($1)
                   ORDER BY plugin_id, key"#,
            ),
            (
                USER_IDENTITY,
                r#"SELECT jsonb_build_object('provider', p.slug, 'subject', i.subject,
                       'created_at', i.created_at, 'last_login_at', i.last_login_at)
                   FROM identity.user_identity i JOIN identity.auth_provider p ON p.id = i.provider_id
                   WHERE i.user_id = ANY($1) ORDER BY p.slug, i.subject"#,
            ),
            // A pending intent to link a provider: which provider and when, never the state,
            // binding, nonce or verifier.
            (
                LINK_LOGIN,
                r#"SELECT jsonb_build_object('provider', COALESCE(p.slug, 'google'),
                       'created_at', l.created_at, 'expires_at', l.expires_at)
                   FROM identity.link_login l LEFT JOIN identity.auth_provider p ON p.id = l.provider_id
                   WHERE l.user_id = ANY($1) ORDER BY l.created_at, l.state_hash"#,
            ),
            // A passkey is exported as its name and two dates; the credential id and the public
            // key are never returned (plan P12).
            (
                PASSKEY,
                r#"SELECT jsonb_build_object('name', name, 'created_at', created_at,
                       'last_used_at', last_used_at)
                   FROM identity.passkey WHERE user_id = ANY($1) ORDER BY created_at, id"#,
            ),
        ];
        let all_emails = emails_of(&mut tx, &ids, emails).await?;
        let mut sections = Vec::new();
        for (store, sql) in queries {
            let query = sqlx::query_scalar(sql).bind(&ids);
            // Only the invite query takes the addresses.
            let query = if sql.contains("$2") {
                query.bind(&all_emails)
            } else {
                query
            };
            let rows: Vec<Value> = query.fetch_all(&mut *tx).await.map_err(|e| db(&e))?;
            if !rows.is_empty() {
                sections.push(ExportedSection {
                    store,
                    rows: rows.into_iter().map(ExportedRow::personal).collect(),
                });
            }
        }
        let requests: Vec<Value> = sqlx::query_scalar(
            r#"SELECT jsonb_build_object('email', email, 'source', source, 'status', status,
                   'role', role, 'requested_at', requested_at, 'confirmed_at', confirmed_at,
                   'decided_at', decided_at)
               FROM identity.signup_request WHERE user_id = ANY($1) OR email_hash = ANY($2)
               ORDER BY requested_at, id"#,
        )
        .bind(&ids)
        .bind(email_hashes(&all_emails))
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| db(&e))?;
        if !requests.is_empty() {
            sections.push(ExportedSection {
                store: SIGNUP_REQUEST,
                rows: requests.into_iter().map(ExportedRow::personal).collect(),
            });
        }
        tx.rollback().await.map_err(|e| db(&e))?;
        Ok(sections)
    }

    /// Erases the users named by `user_ids` and `emails` in both modes (plan D11): refuses the
    /// system user and the last active admin, deactivates each user (revoking sessions, PATs and
    /// agent grants) as the system, then pseudonymizes the row and the connected rows, and
    /// redacts grant reasons with `redact_reason` (candidates selected by `like_patterns`).
    /// Idempotent.
    ///
    /// # Errors
    /// [`PrivacyFailure::Invalid`] for the system user or the last active admin,
    /// [`PrivacyFailure::Unavailable`] on a database failure.
    pub async fn privacy_erase(
        &self,
        user_ids: &[Uuid],
        emails: &[String],
        like_patterns: &[String],
        redact_reason: RedactText<'_>,
    ) -> Result<Vec<Done>, PrivacyFailure> {
        let mut tx = self.privacy_tx().await?;
        let ids = Self::privacy_user_ids(&mut tx, user_ids, emails).await?;
        tx.rollback().await.map_err(|e| db(&e))?;
        // Refuse before changing anything.
        for id in &ids {
            let user = self
                .user(UserId::from_uuid(*id))
                .await
                .map_err(|e| db(&e))?;
            if user.is_some_and(|u| u.is_system) {
                return Err(PrivacyFailure::Invalid(
                    "the system user cannot be erased".to_owned(),
                ));
            }
        }
        let cx = self.system_cx();
        // The addresses to forget invites by, read before the rows are pseudonymized.
        let invite_emails = {
            let mut tx = self.privacy_tx().await?;
            let all = emails_of(&mut tx, &ids, emails).await?;
            tx.rollback().await.map_err(|e| db(&e))?;
            all
        };
        let mut users = 0_u64;
        let (mut sessions, mut pats, mut logins, mut desktop, mut members, mut prefs) =
            (0_u64, 0_u64, 0_u64, 0_u64, 0_u64, 0_u64);
        let (mut credentials, mut resets, mut identities, mut links, mut magic) =
            (0_u64, 0_u64, 0_u64, 0_u64, 0_u64);
        let (mut passkeys, mut passkey_challenges) = (0_u64, 0_u64);
        for id in &ids {
            let uid = UserId::from_uuid(*id);
            match self
                .set_status_unchecked(&cx, uid, crate::UserStatus::Deactivated)
                .await
            {
                Ok(_) => {}
                Err(IdentityError::Conflict(_)) => {
                    return Err(PrivacyFailure::Invalid("last active admin".to_owned()));
                }
                Err(e) => return Err(db(&e)),
            }
            let mut tx = Tx::begin(self.db(), SCHEMA, &cx)
                .await
                .map_err(|e| db(&e))?;
            let n = sqlx::query(
                r#"UPDATE identity."user"
                   SET email = $2, display_name = 'Former member', handle = $3, avatar_url = NULL,
                       google_sub = NULL, last_login_at = NULL, updated_at = $4
                   WHERE id = $1 AND NOT is_system
                     AND (email <> $2 OR display_name <> 'Former member' OR handle <> $3
                          OR avatar_url IS NOT NULL OR google_sub IS NOT NULL
                          OR last_login_at IS NOT NULL)"#,
            )
            .bind(id)
            .bind(erased_email(*id))
            .bind(erased_handle(*id))
            .bind(cx.now())
            .execute(&mut *tx)
            .await
            .map_err(|e| db(&e))?
            .rows_affected();
            users += n;
            sessions += sqlx::query(
                "UPDATE identity.session SET ip = NULL, user_agent = NULL
                 WHERE user_id = $1 AND (ip IS NOT NULL OR user_agent IS NOT NULL)",
            )
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(|e| db(&e))?
            .rows_affected();
            pats += sqlx::query(
                "UPDATE identity.pat SET last_used_ip = NULL, name = 'erased'
                 WHERE user_id = $1 AND (last_used_ip IS NOT NULL OR name <> 'erased')",
            )
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(|e| db(&e))?
            .rows_affected();
            logins += sqlx::query("DELETE FROM identity.cli_login WHERE user_id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await
                .map_err(|e| db(&e))?
                .rows_affected();
            desktop += sqlx::query("DELETE FROM identity.desktop_login WHERE user_id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await
                .map_err(|e| db(&e))?
                .rows_affected();
            members += sqlx::query("DELETE FROM identity.group_member WHERE user_id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await
                .map_err(|e| db(&e))?
                .rows_affected();
            prefs += sqlx::query("DELETE FROM identity.plugin_prefs WHERE user_id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await
                .map_err(|e| db(&e))?
                .rows_affected();
            credentials += sqlx::query("DELETE FROM identity.credential WHERE user_id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await
                .map_err(|e| db(&e))?
                .rows_affected();
            identities += sqlx::query("DELETE FROM identity.user_identity WHERE user_id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await
                .map_err(|e| db(&e))?
                .rows_affected();
            links += sqlx::query("DELETE FROM identity.link_login WHERE user_id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await
                .map_err(|e| db(&e))?
                .rows_affected();
            passkeys += sqlx::query("DELETE FROM identity.passkey WHERE user_id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await
                .map_err(|e| db(&e))?
                .rows_affected();
            passkey_challenges +=
                sqlx::query("DELETE FROM identity.passkey_challenge WHERE user_id = $1")
                    .bind(id)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| db(&e))?
                    .rows_affected();
            resets += sqlx::query("DELETE FROM identity.password_reset WHERE user_id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await
                .map_err(|e| db(&e))?
                .rows_affected();
            magic += crate::magic_link::delete_for_user(&mut tx, *id)
                .await
                .map_err(|e| db(&e))?;
            // Who completed setup: the user row stays (renamed), so ON DELETE SET NULL never
            // fires. The completion date stays.
            sqlx::query(
                "UPDATE identity.instance SET setup_completed_by = NULL \
                 WHERE id AND setup_completed_by = $1",
            )
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(|e| db(&e))?;
            tx.commit().await.map_err(|e| db(&e))?;
            self.evict_user(uid);
        }
        // Invites: unredeemed ones for the subject's addresses are deleted, a redeemed one keeps
        // its row (the audit) with the address pseudonymized like the user's.
        let (invites_deleted, invites_pseudonymized) = {
            let mut tx = Tx::begin(self.db(), SCHEMA, &cx)
                .await
                .map_err(|e| db(&e))?;
            let deleted = sqlx::query(
                "DELETE FROM identity.invite WHERE redeemed_at IS NULL AND email = ANY($1)",
            )
            .bind(&invite_emails)
            .execute(&mut *tx)
            .await
            .map_err(|e| db(&e))?
            .rows_affected();
            let mut pseudonymized = 0_u64;
            for id in &ids {
                pseudonymized += sqlx::query(
                    "UPDATE identity.invite SET email = $2 \
                     WHERE redeemed_user_id = $1 AND email <> $2",
                )
                .bind(id)
                .bind(erased_email(*id))
                .execute(&mut *tx)
                .await
                .map_err(|e| db(&e))?
                .rows_affected();
            }
            tx.commit().await.map_err(|e| db(&e))?;
            (deleted, pseudonymized)
        };
        // Sign-up requests: the subject's own by address, and the approved row of each erased
        // user, which holds only the user id (erasure pseudonymizes the user, so no cascade fires).
        let requests_deleted = {
            let mut tx = Tx::begin(self.db(), SCHEMA, &cx)
                .await
                .map_err(|e| db(&e))?;
            let n = sqlx::query(
                "DELETE FROM identity.signup_request WHERE user_id = ANY($1) OR email_hash = ANY($2)",
            )
            .bind(&ids)
            .bind(email_hashes(&invite_emails))
            .execute(&mut *tx)
            .await
            .map_err(|e| db(&e))?
            .rows_affected();
            tx.commit().await.map_err(|e| db(&e))?;
            n
        };
        // Grant reasons mentioning the subject, whoever the grant is about.
        let mut redacted = 0_u64;
        if !like_patterns.is_empty() {
            let mut tx = Tx::begin(self.db(), SCHEMA, &cx)
                .await
                .map_err(|e| db(&e))?;
            let rows: Vec<(Uuid, String)> = sqlx::query_as(
                r#"SELECT id, reason FROM identity."grant" WHERE reason ILIKE ANY($1)"#,
            )
            .bind(like_patterns)
            .fetch_all(&mut *tx)
            .await
            .map_err(|e| db(&e))?;
            for (id, reason) in rows {
                if let Some(new) = redact_reason(&reason) {
                    sqlx::query(r#"UPDATE identity."grant" SET reason = $2 WHERE id = $1"#)
                        .bind(id)
                        .bind(new)
                        .execute(&mut *tx)
                        .await
                        .map_err(|e| db(&e))?;
                    redacted += 1;
                }
            }
            tx.commit().await.map_err(|e| db(&e))?;
        }
        Ok(vec![
            Done::new(USER, DoneKind::Pseudonymized, users),
            Done::new(SESSION, DoneKind::Pseudonymized, sessions),
            Done::new(PAT, DoneKind::Pseudonymized, pats),
            Done::new(CLI_LOGIN, DoneKind::Deleted, logins),
            Done::new(DESKTOP_LOGIN, DoneKind::Deleted, desktop),
            Done::new(MEMBER, DoneKind::Deleted, members),
            Done::new(PLUGIN_PREFS, DoneKind::Deleted, prefs),
            Done::new(CREDENTIAL, DoneKind::Deleted, credentials),
            Done::new(PASSWORD_RESET, DoneKind::Deleted, resets),
            Done::new(MAGIC_LINK, DoneKind::Deleted, magic),
            Done::new(USER_IDENTITY, DoneKind::Deleted, identities),
            Done::new(LINK_LOGIN, DoneKind::Deleted, links),
            Done::new(PASSKEY, DoneKind::Deleted, passkeys),
            Done::new(PASSKEY_CHALLENGE, DoneKind::Deleted, passkey_challenges),
            Done::new(GRANT, DoneKind::Redacted, redacted),
            Done::new(INVITE, DoneKind::Deleted, invites_deleted),
            Done::new(INVITE, DoneKind::Pseudonymized, invites_pseudonymized),
            Done::new(SIGNUP_REQUEST, DoneKind::Deleted, requests_deleted),
        ])
    }

    /// Deletes the invites that were never redeemed and closed (revoked, or expired without being
    /// revoked) before `cutoff`: the sweeper rule [`INVITE_RULE`] (30 days after expiry or
    /// revocation). Returns how many rows went.
    ///
    /// # Errors
    /// [`PrivacyFailure::Unavailable`] on a database failure.
    pub async fn privacy_expire_invites(
        &self,
        cutoff: wrapt_core::time::Timestamp,
    ) -> Result<u64, PrivacyFailure> {
        let mut tx = self.privacy_tx().await?;
        let n = sqlx::query(
            "DELETE FROM identity.invite \
             WHERE redeemed_at IS NULL AND COALESCE(revoked_at, expires_at) < $1",
        )
        .bind(cutoff)
        .execute(&mut *tx)
        .await
        .map_err(|e| db(&e))?
        .rows_affected();
        tx.commit().await.map_err(|e| db(&e))?;
        Ok(n)
    }

    /// Deletes the `pending` and `denied` sign-up requests decided or confirmed before `cutoff`:
    /// the sweeper rule [`SIGNUP_RULE`] (30 days). An `approved` row holds no address and goes
    /// with the user's erasure; an `unconfirmed` one is pruned by the token sweep at 24 hours.
    /// Returns how many rows went.
    ///
    /// # Errors
    /// [`PrivacyFailure::Unavailable`] on a database failure.
    pub async fn privacy_expire_signup_requests(
        &self,
        cutoff: wrapt_core::time::Timestamp,
    ) -> Result<u64, PrivacyFailure> {
        let mut tx = self.privacy_tx().await?;
        let n = sqlx::query(
            "DELETE FROM identity.signup_request
             WHERE status IN ('pending', 'denied') AND COALESCE(decided_at, confirmed_at) < $1",
        )
        .bind(cutoff)
        .execute(&mut *tx)
        .await
        .map_err(|e| db(&e))?
        .rows_affected();
        tx.commit().await.map_err(|e| db(&e))?;
        Ok(n)
    }
}
