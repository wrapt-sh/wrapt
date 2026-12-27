//! Retention of credentials and sessions that are already dead (retention plan D2). The audit log
//! keeps the sign-in and agent-call history, so these rows are not evidence; they only hold an
//! address and a user agent (class Contact).
//!
//! | Table | Key | Goes when |
//! |---|---|---|
//! | `identity.cli_login` | `identity_cli_login_days` (30) | 30 days after `expires_at`, before its session |
//! | `identity.session` | `identity_session_days` (30) | 30 days after it ended, and no sign-in code references it |
//! | `identity.pat` | `identity_pat_days` (180) | 180 days after it ended |
//! | `identity.agent_token`, `identity.agent_grant` | `identity_agent_grant_days` (90) | 90 days after the grant ended, tokens first |
//!
//! A credential ended at the earlier of its `expires_at` and its `revoked_at` (a revoked one counts
//! from the revocation, even when it was not yet due to expire). An active one (not expired, not
//! revoked) is never touched. Foreign keys into these tables:
//! `cli_login.session_id` and `desktop_login.session_id` (no cascade: the session waits while one
//! exists; `desktop_login` is swept after a day by `identity.tokens.prune`), `link_login.session_id`
//! (cascade, ten minutes), `agent_token.grant_id` (tokens go first, and the grant waits while one
//! remains).
//!
//! Privacy: the registry entry holds these rows under the staff category, without a legal-hold
//! check, as credentials and sign-in records (not entities). Erasure pseudonymizes them in place
//! and deletes the sign-in codes; retention only deletes them later, and nothing here keeps a row
//! longer than its date.

use wrapt_config::RetentionConfig;
use wrapt_core::Ctx;
use wrapt_db::retention::{Purged, RetentionError, Rule};

use crate::{Identity, SCHEMA};

/// When a session, token or grant ended: its expiry, or the revocation when that came first.
const ENDED: &str = "least(expires_at, coalesce(revoked_at, expires_at))";

const CLI_LOGIN: Rule = Rule::new(SCHEMA, "cli_login", "expires_at");

const SESSION: Rule = Rule::new(SCHEMA, "session", "expires_at")
    .dated_by(ENDED)
    .only_where(
        "NOT EXISTS (SELECT 1 FROM identity.cli_login c WHERE c.session_id = session.id) \
         AND NOT EXISTS (SELECT 1 FROM identity.desktop_login d WHERE d.session_id = session.id)",
    );

const PAT: Rule = Rule::new(SCHEMA, "pat", "expires_at").dated_by(ENDED);

const AGENT_TOKEN: Rule = Rule::new(SCHEMA, "agent_token", "expires_at").only_where(
    "EXISTS (SELECT 1 FROM identity.agent_grant g WHERE g.id = grant_id \
       AND least(g.expires_at, coalesce(g.revoked_at, g.expires_at)) < $1)",
);

const AGENT_GRANT: Rule = Rule::new(SCHEMA, "agent_grant", "expires_at")
    .dated_by(ENDED)
    .only_where(
        "NOT EXISTS (SELECT 1 FROM identity.agent_token t WHERE t.grant_id = agent_grant.id)",
    );

/// What one run deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LogsReport {
    /// `identity.cli_login` rows.
    pub cli_logins: Purged,
    /// `identity.session` rows.
    pub sessions: Purged,
    /// `identity.pat` rows.
    pub pats: Purged,
    /// `identity.agent_token` rows of ended grants.
    pub agent_tokens: Purged,
    /// `identity.agent_grant` rows.
    pub agent_grants: Purged,
}

impl Identity {
    /// Deletes ended sessions, sign-in codes, personal access tokens and agent grants past their
    /// horizons, children first. A horizon of 0 keeps that table. Safe to repeat.
    ///
    /// # Errors
    /// A database error. Batches already committed stay deleted.
    #[tracing::instrument(skip_all)]
    pub async fn purge_logs(
        &self,
        cx: &Ctx,
        config: &RetentionConfig,
    ) -> Result<LogsReport, RetentionError> {
        let db = self.db();
        Ok(LogsReport {
            cli_logins: CLI_LOGIN
                .purge(db, cx, config.identity_cli_login_days, None)
                .await?,
            sessions: SESSION
                .purge(db, cx, config.identity_session_days, None)
                .await?,
            pats: PAT.purge(db, cx, config.identity_pat_days, None).await?,
            agent_tokens: AGENT_TOKEN
                .purge(db, cx, config.identity_agent_grant_days, None)
                .await?,
            agent_grants: AGENT_GRANT
                .purge(db, cx, config.identity_agent_grant_days, None)
                .await?,
        })
    }
}
