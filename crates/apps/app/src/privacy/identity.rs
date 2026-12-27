//! Identity's handler and entry (plan D11 "identity"): a source store.

use std::sync::Arc;

use async_trait::async_trait;
use wrapt_identity::Identity;
use wrapt_privacy_api::{
    Category, CategoryUse, Cutoffs, Enforcement, EraseMode, EraseReport, ExpireReport,
    ExportBundle, Finding, LegalBasis, Phase, PrivacyCtx, PrivacyEntry, PrivacyError,
    PrivacyHandler, Retention, RetentionRule, SubjectIdentifiers,
};

use super::{Needles, add_done, authorize, bundle, failure, findings};

/// The module name of the entry.
pub(crate) const MODULE: &str = "identity";

/// The registry entry: every table of the `identity` schema.
pub(crate) fn entry(handler: Arc<IdentityPrivacy>) -> PrivacyEntry {
    PrivacyEntry::new(MODULE)
        .phase(Phase::Source)
        .category(CategoryUse::new(
            Category::Staff,
            "Sign staff in, authorize them and show who did what",
            LegalBasis::Contract,
            &[
                "identity.user",
                "identity.session",
                "identity.group_member",
                "identity.grant",
                "identity.agent_grant",
                "identity.cli_login",
                "identity.desktop_login",
                "identity.invite",
                "identity.plugin_prefs",
                "identity.user_identity",
                // A pending intent to link a provider to a signed-in person (OS6g-2): found,
                // exported without its secrets, erased with the person and expired after ten
                // minutes by the login sweeps.
                "identity.link_login",
                // Who completed instance setup (OS6c): a reference that follows the user row's
                // own erasure (ON DELETE SET NULL); purpose: show who did what.
                "identity.instance",
            ],
        ))
        .category(CategoryUse::new(
            Category::Staff,
            "Sign staff in with a passkey (a name, dates, a public key and a short-lived ceremony state)",
            LegalBasis::Contract,
            &["identity.passkey", "identity.passkey_challenge"],
        ))
        .category(CategoryUse::new(
            Category::Staff,
            "Handle a request to join the workspace",
            LegalBasis::LegitimateInterest,
            &["identity.signup_request"],
        ))
        .category(CategoryUse::new(
            Category::Staff,
            // OV4g: the latest check of a sign-in provider at this address after a move, with the
            // administrator who ran it (`checked_by`, set to null when that user is deleted).
            "Record which administrator checked a sign-in provider at this address after a move",
            LegalBasis::LegitimateInterest,
            &["identity.provider_check"],
        ))
        .category(CategoryUse::new(
            Category::Secrets,
            "Authenticate tokens and passwords (only their hashes are stored)",
            LegalBasis::Contract,
            &[
                "identity.credential",
                "identity.auth_throttle",
                "identity.password_reset",
                // Magic-link rows hold a person's id and SHA-256 hashes only (OS6i).
                "identity.magic_link",
                // Setup tokens hold only SHA-256 hashes of the one-time link and its session (OS6c).
                "identity.setup_token",
                "identity.pat",
                "identity.agent_token",
                "identity.service_account_token",
            ],
        ))
        .not_personal(&[
            "identity.group",
            "identity.oidc_login",
            "identity.ticket",
            "identity.agent_epoch",
            "identity.service_account",
            // The provider registry holds the company's own sign-in configuration, never a person's
            // data; the sealed client secret is a company credential (OS6b, ADR-0019).
            "identity.auth_provider",
            "identity.auth_provider_secret",
            // The sign-up policy lists the company's own domains and mode, never a person (OS6d).
            "identity.signup_policy",
        ])
        .rule(
            RetentionRule::new(
                "identity.tokens",
                Category::Secrets,
                "expired agent and service-account tokens, gateway tickets, desktop sign-in rows, idle sign-in throttle counters, used or expired password-reset and magic-link tokens and passkey ceremony state",
                Retention::Described(
                    "24 hours after expiry (desktop sign-in rows: after creation; throttle counters: after the last failure; reset and magic-link tokens: after use or expiry)",
                ),
                Enforcement::ModuleJob("identity.tokens.prune"),
            )
            .hold_exempt("credentials, not entities"),
        )
        .rule(
            RetentionRule::new(
                "identity.session",
                Category::Staff,
                "sessions and CLI sign-in codes after they ended (address and user agent)",
                Retention::Days(30),
                Enforcement::ModuleJob("identity.retention_logs"),
            )
            .hold_exempt("sign-in records, not entities"),
        )
        .rule(
            RetentionRule::new(
                "identity.pat",
                Category::Secrets,
                "expired or revoked personal access tokens",
                Retention::Days(180),
                Enforcement::ModuleJob("identity.retention_logs"),
            )
            .hold_exempt("credentials, not entities"),
        )
        .rule(
            RetentionRule::new(
                "identity.agent_grant",
                Category::Staff,
                "expired or revoked agent grants with their tokens",
                Retention::Days(90),
                Enforcement::ModuleJob("identity.retention_logs"),
            )
            .hold_exempt("credentials, not entities"),
        )
        .rule(
            RetentionRule::new(
                wrapt_identity::privacy::INVITE_RULE,
                Category::Staff,
                "invites that were never redeemed, after they expired or were revoked",
                Retention::Days(30),
                Enforcement::Sweeper,
            )
            .hold_exempt("access credentials, not entities"),
        )
        .rule(
            RetentionRule::new(
                wrapt_identity::privacy::SIGNUP_RULE,
                Category::Staff,
                "sign-up requests that wait for approval or were denied",
                Retention::Days(30),
                Enforcement::Sweeper,
            )
            .hold_exempt("access requests, not entities"),
        )
        .handler(handler)
}

/// The C15 handler over [`Identity`]'s privacy functions.
pub(crate) struct IdentityPrivacy {
    identity: Identity,
}

impl IdentityPrivacy {
    pub(crate) fn new(identity: Identity) -> Self {
        Self { identity }
    }
}

#[async_trait]
impl PrivacyHandler for IdentityPrivacy {
    fn module(&self) -> &'static str {
        MODULE
    }

    async fn find(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<Vec<Finding>, PrivacyError> {
        authorize(cx)?;
        let s = s.normalized();
        let found = self
            .identity
            .privacy_find(&s.user_ids, &s.emails)
            .await
            .map_err(failure)?;
        Ok(findings(found))
    }

    async fn export(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<ExportBundle, PrivacyError> {
        authorize(cx)?;
        let s = s.normalized();
        let sections = self
            .identity
            .privacy_export(&s.user_ids, &s.emails)
            .await
            .map_err(failure)?;
        Ok(bundle(MODULE, sections))
    }

    async fn erase(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
        _mode: EraseMode,
    ) -> Result<EraseReport, PrivacyError> {
        authorize(cx)?;
        let s = s.normalized();
        // A name that is too short for the redactor is refused at intake; an erase of accounts
        // alone still works without needles.
        let needles = Needles::new(&s)?;
        let done = self
            .identity
            .privacy_erase(&s.user_ids, &s.emails, &needles.patterns, &|t: &str| {
                needles.text(t)
            })
            .await
            .map_err(failure)?;
        let mut report = EraseReport::new();
        add_done(&mut report, done);
        Ok(report)
    }

    async fn expire(
        &self,
        cx: &PrivacyCtx,
        cutoffs: &Cutoffs,
    ) -> Result<ExpireReport, PrivacyError> {
        authorize(cx)?;
        // `identity.tokens` is a module job (`identity.tokens.prune`), not a sweeper rule; the
        // unredeemed invites are the sweeper's (no separate prune job, ADR-0019).
        let mut report = ExpireReport::new();
        if let Some(cutoff) = cutoffs.cutoff(wrapt_identity::privacy::INVITE_RULE) {
            let n = self
                .identity
                .privacy_expire_invites(cutoff)
                .await
                .map_err(failure)?;
            report.add(wrapt_identity::privacy::INVITE_RULE, "identity.invite", n);
        }
        if let Some(cutoff) = cutoffs.cutoff(wrapt_identity::privacy::SIGNUP_RULE) {
            let n = self
                .identity
                .privacy_expire_signup_requests(cutoff)
                .await
                .map_err(failure)?;
            report.add(
                wrapt_identity::privacy::SIGNUP_RULE,
                "identity.signup_request",
                n,
            );
        }
        Ok(report)
    }
}
