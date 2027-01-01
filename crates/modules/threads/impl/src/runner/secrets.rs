//! The delivery of `store:NAME` secrets to a control plane (OS4b-4, ADR-0117): the controller
//! asks for the value of a secret its profile references, over the internal API only.
//!
//! * The profile must exist and reference exactly `store:<secret>`: a secret an administrator
//!   set but no profile names is never delivered.
//! * Another live lease owner is `409 runner_owned`. The route reads the lease and never
//!   acquires or renews it, so a controller that lost the profile cannot read its secrets and a
//!   stray call cannot steal the lease.
//! * The value goes from the store to the response. It is not logged, audited here, or kept;
//!   the integrations service audits every open.

use secrecy::SecretString;
use serde_json::json;
use wrapt_authz::require_step_up;
use wrapt_core::Ctx;
use wrapt_core::refs::{ExternalRef, Ref};
use wrapt_db::{RetryPolicy, retry_tx};
use wrapt_events::{AuditCategory, AuditDraft, AuditOutcome, audit};
use wrapt_integrations_api::{
    IntegrationsError, RUNNER_SECRET_MAX_BYTES, valid_runner_secret_name,
};
use wrapt_threads_api::internal::RunnerSecretDelivery;
use wrapt_threads_api::{RunnerSecretNames, SetRunnerSecret, ThreadsError};

use super::{lease, repo};
use crate::sandbox::{InternalError, system};
use crate::service::{Failure, Service, denied, invalid, unavailable};
use crate::{SCHEMA, ThreadsDeps};

/// What the integrations store's refusal means for the admin API. No message repeats a value.
fn store_error(error: IntegrationsError) -> ThreadsError {
    match error {
        IntegrationsError::Forbidden => ThreadsError::Forbidden,
        IntegrationsError::InvalidConfig(_) => invalid("/value", "Use 1 byte to 64 KiB."),
        IntegrationsError::KeyMissing => ThreadsError::Conflict(
            "No encryption key is configured on this server, so runner secrets cannot be stored."
                .to_owned(),
        ),
        other => unavailable(other),
    }
}

fn checked_name(secret: &str) -> Result<(), ThreadsError> {
    if valid_runner_secret_name(secret) {
        Ok(())
    } else {
        Err(invalid(
            "/secret",
            "Use 1 to 64 lowercase letters, digits, dashes and underscores, starting with a letter or digit.",
        ))
    }
}

impl Service {
    /// Audit row of a secret change: the profile is the subject, the details hold the secret's
    /// name and nothing else. No event: a secret is not a profile change others must see.
    async fn audit_runner_secret(
        &self,
        cx: &Ctx,
        action: &'static str,
        profile: &str,
        secret: &str,
    ) -> Result<(), ThreadsError> {
        let (profile, secret) = (profile.to_owned(), secret.to_owned());
        self.run(cx, move |tx| {
            let (profile, secret) = (profile.clone(), secret.clone());
            Box::pin(async move {
                let reference = ExternalRef::new("thread_runner", profile.as_str())
                    .map(Ref::External)
                    .map_err(unavailable)?;
                audit::record(
                    tx,
                    AuditDraft::new(
                        AuditCategory::Security,
                        action.to_owned(),
                        AuditOutcome::Success,
                    )
                    .subject(reference, super::api::subject_id(&profile))
                    .details(json!({"secret": secret})),
                )
                .await?;
                Ok::<_, Failure>(())
            })
        })
        .await
    }

    pub(crate) async fn set_secret(
        &self,
        cx: &Ctx,
        profile: &str,
        secret: &str,
        input: SetRunnerSecret,
    ) -> Result<(), ThreadsError> {
        self.runner_admin(cx)?;
        require_step_up(cx.principal(), cx.now()).map_err(denied)?;
        checked_name(secret)?;
        if self.runner_row(cx, profile).await?.retired_at.is_some() {
            return Err(ThreadsError::RunnerRetired);
        }
        let value = input.value.expose();
        if value.is_empty() || value.len() > RUNNER_SECRET_MAX_BYTES {
            return Err(invalid("/value", "Use 1 byte to 64 KiB."));
        }
        self.deps
            .runner_secrets
            .set(cx, profile, secret, SecretString::from(value.to_owned()))
            .await
            .map_err(store_error)?;
        self.audit_runner_secret(cx, "threads.runner_secret_set", profile, secret)
            .await
    }

    pub(crate) async fn delete_secret(
        &self,
        cx: &Ctx,
        profile: &str,
        secret: &str,
    ) -> Result<(), ThreadsError> {
        self.runner_admin(cx)?;
        require_step_up(cx.principal(), cx.now()).map_err(denied)?;
        checked_name(secret)?;
        self.runner_row(cx, profile).await?;
        self.deps
            .runner_secrets
            .delete(cx, profile, secret)
            .await
            .map_err(store_error)?;
        self.audit_runner_secret(cx, "threads.runner_secret_delete", profile, secret)
            .await
    }

    pub(crate) async fn secret_names(
        &self,
        cx: &Ctx,
        profile: &str,
    ) -> Result<RunnerSecretNames, ThreadsError> {
        self.runner_admin(cx)?;
        self.runner_row(cx, profile).await?;
        let names = self
            .deps
            .runner_secrets
            .names(cx, profile)
            .await
            .map_err(store_error)?;
        Ok(RunnerSecretNames { names })
    }
}

/// The secret `secret` of `profile` for the controller `owner` of the service account `account`.
///
/// # Errors
/// `RunnerNotBound` (the account is not bound to the profile and cannot claim it; `may_claim` is false for a paired runner's account, which also gets it for an unknown and a retired profile), `NotFound` (unknown profile, no `store:` reference to that name, or no value set),
/// `RunnerOwned`, `RunnerRetired`, `Unavailable`.
pub async fn deliver(
    deps: &ThreadsDeps,
    profile: &str,
    secret: &str,
    owner: Option<&str>,
    account: &str,
    may_claim: bool,
) -> Result<RunnerSecretDelivery, InternalError> {
    let cx = system(deps);
    let caller = service_account_ctx(deps, account);
    let owner = lease::Owner::of(owner, account);
    let (name, wanted, account) = (
        profile.to_owned(),
        format!("store:{secret}"),
        account.to_owned(),
    );
    let now = cx.now();
    let allowed = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let (name, wanted, owner, account) =
            (name.clone(), wanted.clone(), owner.clone(), account.clone());
        Box::pin(async move {
            // A paired caller is authorized before the profile is read, so an unknown name, another
            // runner's profile and a retired one answer alike and a name that exists is not told
            // from one that does not (RS3 D2). Listed callers keep the read first: `404` unknown,
            // `409` retired.
            if !may_claim {
                super::binding::authorize_claiming(tx, &account, &name, None, may_claim, now)
                    .await?;
            }
            let row = repo::get(tx, &name, false)
                .await?
                .ok_or(ThreadsError::NotFound)?;
            if row.retired_at.is_some() {
                return Err(ThreadsError::RunnerRetired.into());
            }
            if may_claim {
                super::binding::authorize_claiming(tx, &account, &name, None, may_claim, now)
                    .await?;
            }
            let referenced = row
                .secret_refs
                .as_object()
                .is_some_and(|refs| refs.values().any(|v| v.as_str() == Some(wanted.as_str())));
            if !referenced {
                return Err(ThreadsError::NotFound.into());
            }
            lease::ensure_not_held_by_other(tx, &name, &owner, now).await?;
            Ok::<_, Failure>(())
        })
    })
    .await
    .map_err(ThreadsError::from);
    // A controller that needs the secret waits for the lease here, before its first poll.
    if matches!(allowed, Err(ThreadsError::RunnerOwned)) && owner.fenced {
        crate::sandbox::note_waiting(deps, &[name], &owner, &account).await;
    }
    allowed?;
    let opened = deps
        .runner_secrets
        .open(&caller, profile, secret)
        .await
        .map_err(unavailable)?;
    let value = opened.ok_or(ThreadsError::NotFound)?;
    Ok(RunnerSecretDelivery::new(value.expose()))
}

/// The context the secret is opened under: the controller's service account (its principal is
/// the system user's, as for every service account, so the actor carries the account name for
/// the audit row `Integrations` writes).
fn service_account_ctx(deps: &ThreadsDeps, account: &str) -> Ctx {
    use wrapt_core::principal::{Principal, PrincipalKind, Role, SYSTEM_USER_ID};
    let actor = wrapt_core::Actor::Integration {
        user_id: SYSTEM_USER_ID,
        integration: format!("service_account:{account}"),
    };
    let principal = Principal::new(SYSTEM_USER_ID, Role::Member, PrincipalKind::ServiceAccount);
    Ctx::builder(actor, principal, deps.clock.clone())
        .build()
        .unwrap_or_else(|_| system(deps))
}
