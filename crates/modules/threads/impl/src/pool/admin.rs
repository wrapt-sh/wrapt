//! The seat pool REST service (plan D6, D20; ADR-0054 as decided 2026-10-26): the whole pool is
//! administrators' (a human administrator: agents never manage seats, members and guests get
//! `403` on reads too), and recording the acceptance of pooled seats or removing a bucket also
//! needs a sign-in from the last 15 minutes.
//!
//! The secret of a credential is accepted by [`Service::set_credential`], sealed at once and never
//! returned, logged or put in an event. Audit rows name the bucket and the action, not the secret.

use async_trait::async_trait;
use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_authz::{require_admin, require_step_up};
use wrapt_core::{Ctx, Version, id::UserId};
use wrapt_db::Tx;
use wrapt_events::{AuditCategory, AuditDraft, AuditOutcome, audit};
use wrapt_threads_api::{
    AcceptPooled, BucketAction, BucketId, BucketProvider, BucketRemovedV2, BucketSharing,
    BucketStatus, CreateBucket, CredentialType, CredentialView, PlanSource, PoolBucket,
    PoolSummary, PoolUnit, PooledAcceptance, SeatPoolService, SetCredential, ThreadsError,
    UpdateBucket, internal::SeatSecret,
};
use wrapt_threads_api::{AiPayerView, SetAiPayer};

use super::account::{self, looks_like_email};
use super::{BucketRow, agent_of, bucket_ref, credential_type_of, emit_bucket_status};
use crate::seats::AccountInfo;
use crate::service::{Failure, Service, denied, invalid, is_agent, unavailable};

const MAX_SECRET: usize = 20_000;

/// How long the optional account lookup may take, well inside the 10 s handler budget.
const PROFILE_BUDGET: std::time::Duration = std::time::Duration::from_secs(4);

fn db_code(e: &sqlx::Error) -> Option<String> {
    match e {
        sqlx::Error::Database(d) => d.code().map(|c| c.to_string()),
        _ => None,
    }
}

impl Service {
    /// Gate, no agents, a human administrator.
    pub(super) fn pool_admin(&self, cx: &Ctx) -> Result<(), ThreadsError> {
        self.enabled(cx)?;
        if is_agent(cx) {
            return Err(ThreadsError::Forbidden);
        }
        require_admin(cx.principal()).map_err(denied)
    }

    /// The buckets as views; `only` narrows to one, `admin` shows credentials and errors.
    async fn bucket_views(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        only: Option<Uuid>,
        admin: bool,
    ) -> Result<Vec<PoolBucket>, ThreadsError> {
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {cols},
                (SELECT count(*) FROM threads.pool_lease l
                  WHERE l.bucket_id = b.id AND l.state <> 'released') AS in_use,
                (SELECT CASE WHEN u.resets_at IS NOT NULL AND u.resets_at <= $1 THEN NULL ELSE u.used_pct END
                   FROM threads.pool_usage u WHERE u.bucket_id = b.id AND u.window_kind = 'five_hour') AS five,
                (SELECT CASE WHEN u.resets_at IS NOT NULL AND u.resets_at <= $1 THEN NULL ELSE u.used_pct END
                   FROM threads.pool_usage u WHERE u.bucket_id = b.id AND u.window_kind = 'weekly') AS weekly,
                c.credential_type, c.fingerprint, c.created_at AS cred_created_at, c.rotated_at
             FROM threads.capacity_bucket b
             LEFT JOIN threads.pool_credential c ON c.bucket_id = b.id AND c.revoked_at IS NULL
             WHERE ($3::uuid IS NULL OR b.id = $3) AND b.removed_at IS NULL
               AND ($4 OR b.sharing <> 'personal' OR b.holder_id = $2)
             ORDER BY b.label",
            cols = BucketRow::COLUMNS
        )))
        .bind(cx.now())
        .bind(cx.principal().user_id.as_uuid())
        .bind(only)
        .bind(admin)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
        let holders = self.holder_chips(tx, cx, only).await?;
        rows.iter()
            .map(|r| {
                let b = BucketRow::from_row(r)?;
                let credential = if admin {
                    let ty: Option<String> = r.try_get("credential_type").map_err(unavailable)?;
                    ty.map(|ty| {
                        Ok::<_, ThreadsError>(CredentialView {
                            credential_type: ty.parse().map_err(|_| unavailable("type"))?,
                            fingerprint: r.try_get("fingerprint").map_err(unavailable)?,
                            created_at: r.try_get("cred_created_at").map_err(unavailable)?,
                            rotated_at: r.try_get("rotated_at").map_err(unavailable)?,
                        })
                    })
                    .transpose()?
                } else {
                    None
                };
                Ok(PoolBucket {
                    id: BucketId::from_uuid(b.id),
                    label: b.label,
                    provider: b.provider,
                    plan: b.plan,
                    plan_source: b.plan_source,
                    account_email: if admin { b.account_email } else { None },
                    account_warning: None,
                    sharing: b.sharing,
                    holder_id: b.holder_id.map(UserId::from_uuid),
                    slots: b.slots,
                    in_use: r.try_get("in_use").map_err(unavailable)?,
                    holders: holders.get(&b.id).cloned().unwrap_or_default(),
                    status: b.status,
                    cooling_until: b.cooling_until,
                    last_error: if admin { b.last_error } else { None },
                    last_checked_at: b.last_checked_at,
                    five_hour_pct: r.try_get("five").map_err(unavailable)?,
                    weekly_pct: r.try_get("weekly").map_err(unavailable)?,
                    credential,
                    version: b.version,
                })
            })
            .collect()
    }

    /// The sessions holding an active or releasing lease, by bucket, resolved for the viewer
    /// (an unreadable thread keeps its key and loses its title).
    async fn holder_chips(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        only: Option<Uuid>,
    ) -> Result<std::collections::HashMap<Uuid, Vec<wrapt_threads_api::EntityChip>>, ThreadsError>
    {
        let rows = sqlx::query(
            "SELECT bucket_id, holder_ref FROM threads.pool_lease
             WHERE state <> 'released' AND ($1::uuid IS NULL OR bucket_id = $1)
             ORDER BY acquired_at, id",
        )
        .bind(only)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
        let mut parsed = Vec::new();
        for r in &rows {
            let bucket: Uuid = r.try_get("bucket_id").map_err(unavailable)?;
            let text: String = r.try_get("holder_ref").map_err(unavailable)?;
            parsed.push((bucket, text.parse::<wrapt_core::refs::Ref>().ok(), text));
        }
        let refs: Vec<wrapt_core::refs::Ref> = parsed.iter().filter_map(|p| p.1.clone()).collect();
        let resolved = if refs.is_empty() {
            Vec::new()
        } else {
            self.deps
                .graph
                .resolve(tx, cx.principal(), &refs)
                .await
                .map_err(unavailable)?
        };
        let mut resolved = resolved.iter();
        let mut out: std::collections::HashMap<Uuid, Vec<wrapt_threads_api::EntityChip>> =
            std::collections::HashMap::new();
        for (bucket, reference, text) in parsed {
            let resolution = reference.and_then(|_| resolved.next());
            let chip = match resolution {
                Some(resolution) => crate::view::chip(&text, resolution),
                None => wrapt_threads_api::EntityChip {
                    reference: text,
                    title: None,
                    chip_state: None,
                    state: "unavailable".to_owned(),
                },
            };
            out.entry(bucket).or_default().push(chip);
        }
        Ok(out)
    }

    async fn one_view(&self, cx: &Ctx, id: Uuid) -> Result<PoolBucket, ThreadsError> {
        let mut tx = self.begin(cx).await?;
        self.bucket_views(&mut tx, cx, Some(id), true)
            .await?
            .into_iter()
            .next()
            .ok_or(ThreadsError::NotFound)
    }

    async fn audit_bucket(
        &self,
        tx: &mut Tx,
        id: Uuid,
        action: &str,
        label: &str,
    ) -> Result<(), Failure> {
        audit::record(
            tx,
            AuditDraft::new(AuditCategory::Security, action, AuditOutcome::Success)
                .subject(bucket_ref(id)?, id)
                .details(json!({"bucket": account::public_label(label)})),
        )
        .await?;
        Ok(())
    }
}

/// What a pasted secret is stored as, and what it says about its account. The Claude credentials
/// JSON is cut down to its access token and the profile is asked for the rest; a Codex
/// `auth.json` is stored whole and read locally.
async fn inspect_secret(
    service: &Service,
    credential_type: CredentialType,
    secret: &str,
) -> Result<(String, AccountInfo), ThreadsError> {
    match credential_type {
        CredentialType::ClaudeOauthToken => {
            let parsed = account::parse_claude_secret(secret)?;
            // The lookup is optional: a stalled provider must not eat the request's budget, so
            // it is cut short and the account stays unknown.
            let probed = tokio::time::timeout(
                PROFILE_BUDGET,
                service.deps.probe.profile(
                    BucketProvider::Anthropic,
                    credential_type,
                    &SeatSecret::new(&parsed.access_token),
                ),
            )
            .await
            .unwrap_or_default();
            let info = AccountInfo {
                email: probed.email,
                plan: parsed.plan.or(probed.plan),
            };
            Ok((parsed.access_token, info))
        }
        CredentialType::CodexAuthJson => Ok((secret.to_owned(), account::codex_info(secret))),
        // An API key is stored as it is and says nothing about its account (OS5c-1).
        CredentialType::AnthropicApiKey | CredentialType::OpenaiApiKey => {
            account::check_api_key(secret)?;
            Ok((
                secret.to_owned(),
                AccountInfo {
                    email: None,
                    plan: Some(account::API_KEY_PLAN.to_owned()),
                },
            ))
        }
    }
}

/// A free label for a bucket: the default form of `plan` and `email` (then ` (2)`, ` (3)`), or
/// the first free `Claude seat N` when neither is known. `exclude` is the bucket being renamed.
pub(crate) async fn generated_label(
    tx: &mut Tx,
    provider: BucketProvider,
    plan: Option<&str>,
    email: Option<&str>,
    exclude: Option<Uuid>,
) -> Result<String, ThreadsError> {
    let known =
        plan.is_some_and(|p| !p.trim().is_empty()) || email.is_some_and(|e| !e.trim().is_empty());
    let live: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM threads.capacity_bucket
         WHERE provider = $1 AND removed_at IS NULL AND ($2::uuid IS NULL OR id <> $2)",
    )
    .bind(provider.as_str())
    .bind(exclude)
    .fetch_one(&mut **tx)
    .await
    .map_err(unavailable)?;
    let base = account::default_label(plan, email, provider, live + 1);
    for attempt in 0..1000_i64 {
        let candidate = match (known, attempt) {
            (true, 0) => base.clone(),
            (true, n) => format!("{} ({})", base.chars().take(90).collect::<String>(), n + 1),
            (false, n) => account::seat_label(provider, live + 1 + n),
        };
        let taken: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM threads.capacity_bucket
              WHERE label = $1 AND removed_at IS NULL AND ($2::uuid IS NULL OR id <> $2))",
        )
        .bind(&candidate)
        .bind(exclude)
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)?;
        if !taken {
            return Ok(candidate);
        }
    }
    Err(unavailable("label"))
}

fn clean_email(email: Option<&str>) -> Result<Option<String>, ThreadsError> {
    match email.map(str::trim).filter(|e| !e.is_empty()) {
        None => Ok(None),
        Some(e) if looks_like_email(e) => Ok(Some(e.to_owned())),
        Some(_) => Err(invalid(
            "/account_email",
            "Use an email address of at most 254 characters.",
        )),
    }
}

fn clean_label(label: &str) -> Result<String, ThreadsError> {
    let label = label.trim();
    if label.is_empty() || label.chars().count() > 100 {
        return Err(invalid("/label", "Use 1 to 100 characters."));
    }
    Ok(label.to_owned())
}

fn clean_plan(plan: Option<&str>) -> Result<String, ThreadsError> {
    let plan = plan.unwrap_or_default().trim();
    if plan.chars().count() > 100 {
        return Err(invalid("/plan", "Use at most 100 characters."));
    }
    Ok(plan.to_owned())
}

/// Slots a Codex bucket gets when the administrator names none: the host runner's default
/// `max_running`, so one login serves every thread a worktree runner runs at once (ADR-0054,
/// "Amendment (2026-12-09)"). On any other runner a Codex bucket serves one thread at a time
/// whatever it stores (`pool::SLOTS`).
pub(crate) const DEFAULT_CODEX_SLOTS: i64 = 4;

fn clean_slots(slots: i64) -> Result<i64, ThreadsError> {
    if (1..=20).contains(&slots) {
        Ok(slots)
    } else {
        Err(invalid("/slots", "Use 1 to 20 slots."))
    }
}

/// The cleaned note and reference of an acceptance (the length limits of the table).
pub(super) fn clean_acceptance(input: AcceptPooled) -> Result<(String, String), ThreadsError> {
    let note = input.note.unwrap_or_default().trim().to_owned();
    let reference = input.reference.unwrap_or_default().trim().to_owned();
    if note.chars().count() > 2000 {
        return Err(invalid("/note", "Use at most 2000 characters."));
    }
    if reference.chars().count() > 500 {
        return Err(invalid("/reference", "Use at most 500 characters."));
    }
    Ok((note, reference))
}

/// Records an acceptance of pooled seats by the caller, with its audit row, in `tx`; returns its id.
pub(super) async fn insert_acceptance(
    service: &Service,
    tx: &mut Tx,
    cx: &Ctx,
    note: &str,
    reference: &str,
) -> Result<Uuid, Failure> {
    let id = Uuid::now_v7();
    insert_acceptance_as(service, tx, cx, id, note, reference).await?;
    Ok(id)
}

async fn insert_acceptance_as(
    service: &Service,
    tx: &mut Tx,
    cx: &Ctx,
    id: Uuid,
    note: &str,
    reference: &str,
) -> Result<(), Failure> {
    sqlx::query(
        "INSERT INTO threads.pooled_acceptance (id, accepted_by, accepted_at, note, reference)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(id)
    .bind(cx.principal().user_id.as_uuid())
    .bind(cx.now())
    .bind(note)
    .bind(reference)
    .execute(&mut **tx)
    .await?;
    service
        .audit_bucket(tx, id, "threads.pooled_accepted", "pool")
        .await?;
    Ok(())
}

#[async_trait]
impl SeatPoolService for Service {
    async fn buckets(&self, cx: &Ctx) -> Result<Vec<PoolBucket>, ThreadsError> {
        self.pool_admin(cx)?;
        let mut tx = self.begin(cx).await?;
        self.bucket_views(&mut tx, cx, None, true).await
    }

    async fn summary(&self, cx: &Ctx) -> Result<PoolSummary, ThreadsError> {
        self.pool_admin(cx)?;
        let mut tx = self.begin(cx).await?;
        let rows = sqlx::query(
            "SELECT b.slots, b.status,
                    (SELECT count(*) FROM threads.pool_lease l
                      WHERE l.bucket_id = b.id AND l.state <> 'released') AS in_use
             FROM threads.capacity_bucket b
             JOIN threads.pool_credential c ON c.bucket_id = b.id AND c.revoked_at IS NULL
             WHERE b.status <> 'disabled' AND b.removed_at IS NULL",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let mut buckets = Vec::new();
        for r in &rows {
            let slots: i64 = r.try_get("slots").map_err(unavailable)?;
            let in_use: i64 = r.try_get("in_use").map_err(unavailable)?;
            let status: String = r.try_get("status").map_err(unavailable)?;
            buckets.push((slots, in_use, status));
        }
        let unit = if buckets.iter().all(|(slots, _, _)| *slots == 1) {
            PoolUnit::Accounts
        } else {
            PoolUnit::Slots
        };
        let healthy = |s: &str| s == BucketStatus::Ok.as_str();
        let cooling = i64::try_from(
            buckets
                .iter()
                .filter(|(_, _, s)| s == BucketStatus::Cooling.as_str())
                .count(),
        )
        .map_err(unavailable)?;
        let (busy, total, free) = match unit {
            PoolUnit::Accounts => (
                buckets.iter().filter(|(_, used, _)| *used > 0).count(),
                buckets.len(),
                buckets
                    .iter()
                    .filter(|(_, used, s)| *used == 0 && healthy(s))
                    .count(),
            ),
            PoolUnit::Slots => (
                usize::try_from(buckets.iter().map(|(_, used, _)| *used).sum::<i64>())
                    .map_err(unavailable)?,
                usize::try_from(buckets.iter().map(|(slots, _, _)| *slots).sum::<i64>())
                    .map_err(unavailable)?,
                usize::try_from(
                    buckets
                        .iter()
                        .filter(|(_, _, s)| healthy(s))
                        .map(|(slots, used, _)| (slots - used).max(0))
                        .sum::<i64>(),
                )
                .map_err(unavailable)?,
            ),
        };
        let n = |v: usize| i64::try_from(v).map_err(unavailable);
        Ok(PoolSummary {
            busy: n(busy)?,
            total: n(total)?,
            unit,
            free: n(free)?,
            cooling,
        })
    }

    async fn create_bucket(
        &self,
        cx: &Ctx,
        input: CreateBucket,
    ) -> Result<PoolBucket, ThreadsError> {
        self.pool_admin(cx)?;
        let label = match input.label.as_deref().map(str::trim) {
            Some(l) if !l.is_empty() => Some(clean_label(l)?),
            _ => None,
        };
        let typed_plan = clean_plan(input.plan.as_deref())?;
        let typed_email = clean_email(input.account_email.as_deref())?;
        let slots = clean_slots(input.slots.unwrap_or(match input.provider {
            BucketProvider::Anthropic
            | BucketProvider::AnthropicApi
            | BucketProvider::OpenaiApi => 2,
            BucketProvider::Openai => DEFAULT_CODEX_SLOTS,
        }))?;
        match (input.sharing, input.holder_id) {
            (BucketSharing::Pooled, Some(_)) => {
                return Err(invalid("/holder_id", "A pooled bucket has no holder."));
            }
            (BucketSharing::Personal | BucketSharing::OrgSeat, None) => {
                return Err(invalid(
                    "/holder_id",
                    "A personal or organisation seat needs a holder.",
                ));
            }
            _ => {}
        }
        // The credential is read before the transaction: the Claude profile is a network call.
        let credential = match &input.credential {
            Some(c) => {
                if !self.deps.seats.configured() {
                    return Err(ThreadsError::SeatStoreUnconfigured);
                }
                if credential_type_of(input.provider) != c.credential_type {
                    return Err(invalid(
                        "/credential/credential_type",
                        "The credential does not fit the provider.",
                    ));
                }
                let secret = c.secret.trim();
                if secret.is_empty() || secret.len() > MAX_SECRET {
                    return Err(invalid("/credential/secret", "Use 1 to 20000 characters."));
                }
                let (stored, info) = inspect_secret(self, c.credential_type, secret)
                    .await
                    .map_err(|e| match e {
                        ThreadsError::Invalid(_) => invalid(
                            "/credential/secret",
                            "The credentials JSON has no access token.",
                        ),
                        other => other,
                    })?;
                Some((c.credential_type, stored, info))
            }
            None => None,
        };
        let detected = credential
            .as_ref()
            .map(|(_, _, info)| info.clone())
            .unwrap_or_default();
        let (plan, plan_source) = if !typed_plan.is_empty() {
            (typed_plan, PlanSource::Manual)
        } else if let Some(p) = detected.plan.clone() {
            (p, PlanSource::Credential)
        } else {
            (String::new(), PlanSource::Manual)
        };
        let email = typed_email.or(detected.email);
        let id = Uuid::now_v7();
        let service = self.clone();
        self.run(cx, move |tx| {
            let (label, plan, email, credential, input, service, cx) = (
                label.clone(),
                plan.clone(),
                email.clone(),
                credential.clone(),
                input.clone(),
                service.clone(),
                cx.clone(),
            );
            Box::pin(async move {
                let (label, label_auto) = match label {
                    Some(l) => (l, false),
                    None => (
                        generated_label(
                            tx,
                            input.provider,
                            Some(plan.as_str()),
                            email.as_deref(),
                            None,
                        )
                        .await?,
                        true,
                    ),
                };
                let inserted = sqlx::query(
                    "INSERT INTO threads.capacity_bucket
                        (id, label, provider, plan, sharing, holder_id, slots, created_at, updated_at, created_by,
                         account_email, plan_source, label_auto)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $8, $9, $10, $11, $12)",
                )
                .bind(id)
                .bind(&label)
                .bind(input.provider.as_str())
                .bind(&plan)
                .bind(input.sharing.as_str())
                .bind(input.holder_id.map(|u| u.as_uuid()))
                .bind(slots)
                .bind(cx.now())
                .bind(cx.principal().user_id.as_uuid())
                .bind(&email)
                .bind(plan_source.as_str())
                .bind(label_auto)
                .execute(&mut **tx)
                .await;
                match inserted {
                    Ok(_) => {}
                    Err(e) if db_code(&e).as_deref() == Some("23505") => {
                        return Err(ThreadsError::Conflict("A bucket with this label exists.".into()).into());
                    }
                    Err(e) if db_code(&e).as_deref() == Some("23503") => {
                        return Err(invalid("/holder_id", "Unknown person.").into());
                    }
                    Err(e) => return Err(e.into()),
                }
                if let Some((credential_type, stored, _)) = &credential {
                    let sealed = service.deps.seats.seal(*credential_type, stored)?;
                    sqlx::query(
                        "INSERT INTO threads.pool_credential
                            (id, bucket_id, credential_type, ciphertext, nonce, key_id, fingerprint, created_by, created_at)
                         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
                    )
                    .bind(Uuid::now_v7())
                    .bind(id)
                    .bind(credential_type.as_str())
                    .bind(&sealed.ciphertext)
                    .bind(&sealed.nonce)
                    .bind(&sealed.key_id)
                    .bind(&sealed.fingerprint)
                    .bind(cx.principal().user_id.as_uuid())
                    .bind(cx.now())
                    .execute(&mut **tx)
                    .await?;
                    service.audit_bucket(tx, id, "threads.credential_set", &label).await?;
                }
                service.audit_bucket(tx, id, "threads.bucket_created", &label).await?;
                Ok::<_, Failure>(())
            })
        })
        .await?;
        self.one_view(cx, id).await
    }

    async fn update_bucket(
        &self,
        cx: &Ctx,
        id: BucketId,
        input: UpdateBucket,
        expected: Option<Version>,
    ) -> Result<PoolBucket, ThreadsError> {
        self.pool_admin(cx)?;
        let label = input.label.as_deref().map(clean_label).transpose()?;
        let label_given = label.is_some();
        let plan = input
            .plan
            .as_deref()
            .map(|p| clean_plan(Some(p)))
            .transpose()?;
        // A blank plan hands the plan back to the credential, to be filled at the next rotation.
        let plan_source = plan.as_ref().map(|p| {
            if p.is_empty() {
                PlanSource::Credential
            } else {
                PlanSource::Manual
            }
        });
        // Omitted keeps the email; null or a blank string clears it.
        let email_change = input.account_email.is_some();
        let email = clean_email(input.account_email.as_ref().and_then(|e| e.as_deref()))?;
        let slots = input.slots;
        self.run(cx, move |tx| {
            let (label, plan, email, cx) = (label.clone(), plan.clone(), email.clone(), cx.clone());
            Box::pin(async move {
                let b = BucketRow::lock(tx, id.as_uuid())
                    .await?
                    .ok_or(ThreadsError::NotFound)?;
                if let Some(expected) = expected.filter(|e| *e != b.version) {
                    let _ = expected;
                    return Err(ThreadsError::VersionConflict { current: b.version }.into());
                }
                let slots = slots.map(clean_slots).transpose()?;
                let version = b.version.next().ok_or_else(|| unavailable("version"))?;
                // A generated label follows the plan and email it was made from; a label an
                // administrator chose stays.
                let label = match label {
                    None if b.label_auto && (plan.is_some() || email_change) => {
                        let new_plan = plan.clone().unwrap_or_else(|| b.plan.clone());
                        let new_email = if email_change {
                            email.clone()
                        } else {
                            b.account_email.clone()
                        };
                        Some(
                            generated_label(
                                tx,
                                b.provider,
                                Some(new_plan.as_str()),
                                new_email.as_deref(),
                                Some(b.id),
                            )
                            .await?,
                        )
                    }
                    other => other,
                };
                let clear_auto = label_given;
                let updated = sqlx::query(
                    "UPDATE threads.capacity_bucket SET label = COALESCE($2, label),
                            label_auto = CASE WHEN $10 THEN false ELSE label_auto END,
                            plan = COALESCE($3, plan), slots = COALESCE($4, slots),
                            plan_source = COALESCE($7, plan_source),
                            account_email = CASE WHEN $8 THEN $9 ELSE account_email END,
                            version = $5, updated_at = $6 WHERE id = $1",
                )
                .bind(b.id)
                .bind(&label)
                .bind(&plan)
                .bind(slots)
                .bind(version)
                .bind(cx.now())
                .bind(plan_source.map(PlanSource::as_str))
                .bind(email_change)
                .bind(&email)
                .bind(clear_auto)
                .execute(&mut **tx)
                .await;
                match updated {
                    Ok(_) => Ok::<_, Failure>(()),
                    Err(e) if db_code(&e).as_deref() == Some("23505") => Err(
                        ThreadsError::Conflict("A bucket with this label exists.".into()).into(),
                    ),
                    Err(e) => Err(e.into()),
                }
            })
        })
        .await?;
        self.one_view(cx, id.as_uuid()).await
    }

    async fn set_credential(
        &self,
        cx: &Ctx,
        id: BucketId,
        input: SetCredential,
    ) -> Result<PoolBucket, ThreadsError> {
        self.pool_admin(cx)?;
        if !self.deps.seats.configured() {
            return Err(ThreadsError::SeatStoreUnconfigured);
        }
        let secret = input.secret.trim();
        if secret.is_empty() || secret.len() > MAX_SECRET {
            return Err(invalid("/secret", "Use 1 to 20000 characters."));
        }
        let credential_type = input.credential_type;
        // Read before the transaction: the Claude profile is a network call.
        let (stored, info) = inspect_secret(self, credential_type, secret).await?;
        let service = self.clone();
        let warning = self.run(cx, move |tx| {
            let (stored, info, service, cx) = (stored.clone(), info.clone(), service.clone(), cx.clone());
            Box::pin(async move {
                let b = BucketRow::lock(tx, id.as_uuid())
                    .await?
                    .ok_or(ThreadsError::NotFound)?;
                if credential_type_of(b.provider) != credential_type {
                    return Err(invalid("/credential_type", "The credential does not fit the provider.").into());
                }
                let sealed = service.deps.seats.seal(credential_type, &stored)?;
                let updated = sqlx::query(
                    "UPDATE threads.pool_credential SET credential_type = $2, ciphertext = $3, nonce = $4,
                            key_id = $5, fingerprint = $6, rotated_at = $7,
                            login_revision = login_revision + 1
                     WHERE bucket_id = $1 AND revoked_at IS NULL",
                )
                .bind(b.id)
                .bind(credential_type.as_str())
                .bind(&sealed.ciphertext)
                .bind(&sealed.nonce)
                .bind(&sealed.key_id)
                .bind(&sealed.fingerprint)
                .bind(cx.now())
                .execute(&mut **tx)
                .await?
                .rows_affected();
                if updated == 0 {
                    sqlx::query(
                        "INSERT INTO threads.pool_credential
                            (id, bucket_id, credential_type, ciphertext, nonce, key_id, fingerprint, created_by, created_at)
                         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
                    )
                    .bind(Uuid::now_v7())
                    .bind(b.id)
                    .bind(credential_type.as_str())
                    .bind(&sealed.ciphertext)
                    .bind(&sealed.nonce)
                    .bind(&sealed.key_id)
                    .bind(&sealed.fingerprint)
                    .bind(cx.principal().user_id.as_uuid())
                    .bind(cx.now())
                    .execute(&mut **tx)
                    .await?;
                }
                // A manual plan always wins; a detected one fills a credential-sourced plan.
                // A plan nobody typed (blank) is also filled from the credential.
                let (plan, plan_source) = match (&info.plan, b.plan_source) {
                    (Some(p), PlanSource::Credential) => (p.clone(), PlanSource::Credential),
                    (Some(p), PlanSource::Manual) if b.plan.is_empty() => {
                        (p.clone(), PlanSource::Credential)
                    }
                    _ => (b.plan.clone(), b.plan_source),
                };
                let email = info.email.clone().or_else(|| b.account_email.clone());
                let warning = match (&b.account_email, &info.email) {
                    (Some(old), Some(new)) if !old.eq_ignore_ascii_case(new) => Some(format!(
                        "This credential belongs to a different account than the one on record ({old})."
                    )),
                    _ => None,
                };
                let label = if b.label_auto {
                    generated_label(tx, b.provider, Some(plan.as_str()), email.as_deref(), Some(b.id))
                        .await?
                } else {
                    b.label.clone()
                };
                let version = b.version.next().ok_or_else(|| unavailable("version"))?;
                sqlx::query(
                    "UPDATE threads.capacity_bucket SET version = $2, updated_at = $3, plan = $4,
                            account_email = $5, label = $6, plan_source = $7 WHERE id = $1",
                )
                .bind(b.id)
                .bind(version)
                .bind(cx.now())
                .bind(&plan)
                .bind(&email)
                .bind(&label)
                .bind(plan_source.as_str())
                .execute(&mut **tx)
                .await?;
                service
                    .audit_bucket(tx, b.id, "threads.credential_set", &label)
                    .await?;
                Ok::<_, Failure>(warning)
            })
        })
        .await?;
        let mut view = self.one_view(cx, id.as_uuid()).await?;
        view.account_warning = warning;
        Ok(view)
    }

    async fn bucket_action(
        &self,
        cx: &Ctx,
        id: BucketId,
        action: BucketAction,
    ) -> Result<PoolBucket, ThreadsError> {
        self.pool_admin(cx)?;
        let service = self.clone();
        self.run(cx, move |tx| {
            let (service, cx) = (service.clone(), cx.clone());
            Box::pin(async move {
                let mut b = BucketRow::lock(tx, id.as_uuid())
                    .await?
                    .ok_or(ThreadsError::NotFound)?;
                let from = b.status;
                b.status = match action {
                    BucketAction::Disable => BucketStatus::Disabled,
                    BucketAction::Drain => BucketStatus::Draining,
                    BucketAction::Enable => BucketStatus::Ok,
                };
                if b.status != from {
                    b.version = b.version.next().ok_or_else(|| unavailable("version"))?;
                    if action == BucketAction::Enable {
                        b.cooling_until = None;
                    }
                    sqlx::query(
                        "UPDATE threads.capacity_bucket SET status = $2, cooling_until = $3,
                                version = $4, updated_at = $5 WHERE id = $1",
                    )
                    .bind(b.id)
                    .bind(b.status.as_str())
                    .bind(b.cooling_until)
                    .bind(b.version)
                    .bind(cx.now())
                    .execute(&mut **tx)
                    .await?;
                    emit_bucket_status(&service.deps, tx, &b, from).await?;
                }
                service
                    .audit_bucket(
                        tx,
                        b.id,
                        &format!("threads.bucket_{}", action.as_str()),
                        &b.label,
                    )
                    .await?;
                Ok::<_, Failure>(())
            })
        })
        .await?;
        self.one_view(cx, id.as_uuid()).await
    }

    async fn remove_bucket(
        &self,
        cx: &Ctx,
        id: BucketId,
        expected: Option<Version>,
    ) -> Result<(), ThreadsError> {
        self.pool_admin(cx)?;
        require_step_up(cx.principal(), cx.now()).map_err(denied)?;
        let service = self.clone();
        let label = self
            .run(cx, move |tx| {
                let (service, cx) = (service.clone(), cx.clone());
                Box::pin(async move {
                    let b = BucketRow::lock(tx, id.as_uuid())
                        .await?
                        .ok_or(ThreadsError::NotFound)?;
                    if let Some(expected) = expected.filter(|e| *e != b.version) {
                        let _ = expected;
                        return Err(ThreadsError::VersionConflict { current: b.version }.into());
                    }
                    // A lease that is not released (active or releasing) still holds a slot and
                    // may still need its credential scrubbed.
                    let live: bool = sqlx::query_scalar(
                        "SELECT EXISTS (SELECT 1 FROM threads.pool_lease
                         WHERE bucket_id = $1 AND state <> 'released')",
                    )
                    .bind(b.id)
                    .fetch_one(&mut **tx)
                    .await?;
                    if live {
                        return Err(ThreadsError::BucketInUse.into());
                    }
                    sqlx::query(
                        "UPDATE threads.capacity_bucket SET removed_at = $2, updated_at = $2,
                                version = $3 WHERE id = $1",
                    )
                    .bind(b.id)
                    .bind(cx.now())
                    .bind(b.version.next().ok_or_else(|| unavailable("version"))?)
                    .execute(&mut **tx)
                    .await?;
                    service
                        .audit_bucket(tx, b.id, "threads.bucket_removed", &b.label)
                        .await?;
                    super::emit_bucket(
                        &service.deps.events,
                        tx,
                        b.id,
                        b.version.next().ok_or_else(|| unavailable("version"))?,
                        "threads.bucket.removed",
                        &BucketRemovedV2 {
                            bucket_id: b.id,
                            label: account::public_label(&b.label),
                            agent: agent_of(b.provider),
                            by: cx.principal().user_id.as_uuid(),
                        },
                    )
                    .await?;
                    Ok::<_, Failure>(b)
                })
            })
            .await?;
        // The alert of an unhealthy seat has nothing left to say. The Inbox is the shell's, so
        // this runs after the removal committed; a failure leaves a stale item the person can
        // mark done, and never undoes the removal.
        if let Some(inbox) = self.deps.inbox.get() {
            let dedupe = format!("bucket_unhealthy:{}", label.id);
            if let Err(error) = inbox.resolve(cx, "threads.bucket_unhealthy", &dedupe).await {
                tracing::warn!(%error, "the unhealthy-seat alert of a removed bucket was not resolved");
            }
        }
        Ok(())
    }

    async fn check_bucket(&self, cx: &Ctx, id: BucketId) -> Result<PoolBucket, ThreadsError> {
        self.pool_admin(cx)?;
        super::health::check_bucket(&self.deps, id.as_uuid()).await?;
        self.one_view(cx, id.as_uuid()).await
    }

    async fn accept_pooled(
        &self,
        cx: &Ctx,
        input: AcceptPooled,
    ) -> Result<PooledAcceptance, ThreadsError> {
        self.pool_admin(cx)?;
        require_step_up(cx.principal(), cx.now()).map_err(denied)?;
        let (note, reference) = clean_acceptance(input)?;
        let id = Uuid::now_v7();
        let service = self.clone();
        self.run(cx, move |tx| {
            let (note, reference, service, cx) =
                (note.clone(), reference.clone(), service.clone(), cx.clone());
            Box::pin(async move {
                insert_acceptance_as(&service, tx, &cx, id, &note, &reference).await?;
                Ok::<_, Failure>(())
            })
        })
        .await?;
        let all = self.pooled_acceptances(cx).await?;
        all.into_iter()
            .find(|a| a.id == id)
            .ok_or(ThreadsError::Unavailable)
    }

    async fn ai_payer(&self, cx: &Ctx) -> Result<AiPayerView, ThreadsError> {
        self.payer_get(cx).await
    }

    async fn set_ai_payer(&self, cx: &Ctx, input: SetAiPayer) -> Result<AiPayerView, ThreadsError> {
        self.payer_set(cx, input).await
    }

    async fn pooled_acceptances(&self, cx: &Ctx) -> Result<Vec<PooledAcceptance>, ThreadsError> {
        self.pool_admin(cx)?;
        let mut tx = self.begin(cx).await?;
        let rows = sqlx::query(
            "SELECT id, accepted_by, accepted_at, note, reference FROM threads.pooled_acceptance
             ORDER BY accepted_at DESC, id DESC",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        rows.iter()
            .map(|r| {
                Ok(PooledAcceptance {
                    id: r.try_get("id").map_err(unavailable)?,
                    accepted_by: UserId::from_uuid(r.try_get("accepted_by").map_err(unavailable)?),
                    accepted_at: r.try_get("accepted_at").map_err(unavailable)?,
                    note: r.try_get("note").map_err(unavailable)?,
                    reference: r.try_get("reference").map_err(unavailable)?,
                })
            })
            .collect()
    }
}
