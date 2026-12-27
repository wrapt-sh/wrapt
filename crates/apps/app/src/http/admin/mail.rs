//! Instance mail settings routes (OS6j, ADR-0120 step 8): the status, the save and the test
//! message. Administrators only (a member gets 404); a save and a test also need a fresh browser
//! sign-in, and a personal access token is refused. The SMTP password goes into the integrations
//! vault under a new opaque reference and is never read back through these routes.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::HeaderValue;
use axum::http::header::RETRY_AFTER;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;
use utoipa_axum::routes;
use wrapt_authz::{require_admin, require_step_up};
use wrapt_core::id::UserId;
use wrapt_core::{ErrorCode, FieldError, Problem, Version};
use wrapt_db::Tx;
use wrapt_events::{AuditCategory, AuditDraft, AuditOutcome};
use wrapt_http::{ApiError, Ctx, Json};
use wrapt_integrations_api::{IntegrationsError, MAIL_SECRET_MAX_BYTES};
use wrapt_mail::templates::TestEmail;
use wrapt_mail_api::{Delivered, EmailError, EmailMessage, Mailbox, codes as mail_codes};
use wrapt_settings::{GuardedWrite, SettingsError};

use crate::Platform;
use crate::mail_settings::{
    DeliveryTls, DeliveryTransport, MailDelivery, Resolver, Source, VAULT_ENV_VAR, problems,
    source_of,
};
use crate::settings::MAIL_DELIVERY;

/// The most the route waits for a provider, below the HTTP handler cap so a stalled relay answers
/// `timeout` instead of a generic 503.
const TEST_DEADLINE: Duration = Duration::from_secs(8);
/// One test per administrator in this many seconds ...
const TEST_GAP_SECS: i64 = 20;
/// ... and this many per hour.
const TEST_PER_HOUR: usize = 10;

#[derive(Clone)]
struct MailRoutes {
    platform: Platform,
    throttle: Arc<Throttle>,
}

pub(super) fn routes(platform: Platform) -> wrapt_http::ApiRouter {
    let api = wrapt_http::ApiRouter::<MailRoutes>::new()
        .routes(routes!(admin_mail_get, admin_mail_update))
        .routes(routes!(admin_mail_test));
    wrapt_http::ApiRouter::new()
        .nest("/api/v1", api)
        .with_state(MailRoutes {
            platform,
            throttle: Arc::new(Throttle::default()),
        })
}

// ------------------------------------------------------------------ throttle

/// Per administrator, in memory: one test per 20 seconds and ten per hour. The route needs a
/// fresh session and the recipient is fixed, so a per-process limit is enough.
#[derive(Default)]
struct Throttle {
    calls: Mutex<HashMap<UserId, Vec<i64>>>,
}

impl Throttle {
    /// Records a call at `now` (microseconds), or answers how many seconds to wait.
    fn admit(&self, user: UserId, now: i64) -> Result<(), u64> {
        let mut calls = self
            .calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let hour = 3600 * 1_000_000;
        let list = calls.entry(user).or_default();
        list.retain(|at| now - *at < hour);
        let wait = |micros: i64| {
            u64::try_from((micros + 999_999) / 1_000_000)
                .unwrap_or(1)
                .max(1)
        };
        if let Some(last) = list.last()
            && now - *last < TEST_GAP_SECS * 1_000_000
        {
            return Err(wait(TEST_GAP_SECS * 1_000_000 - (now - *last)));
        }
        if list.len() >= TEST_PER_HOUR {
            return Err(wait(hour - (now - list[0])));
        }
        list.push(now);
        Ok(())
    }
}

// ------------------------------------------------------------------ status

/// The SMTP relay as the screen shows it. The password is only a flag.
#[derive(Serialize, ToSchema)]
struct SmtpStatus {
    host: String,
    port: u16,
    /// `none`, `starttls` or `tls`.
    tls: String,
    username: Option<String>,
    /// Whether a password is stored. The value is never returned.
    password_set: bool,
}

/// SES as the screen shows it.
#[derive(Serialize, ToSchema)]
struct SesStatus {
    region: String,
    role_arn: Option<String>,
}

/// Whether secrets can be stored on this server.
#[derive(Serialize, ToSchema)]
struct VaultStatus {
    available: bool,
    /// The environment variable that holds the encryption key.
    env_var: String,
}

/// The non-secret summary of the server configuration's `[mail]`, when it is the source.
#[derive(Serialize, ToSchema)]
struct ConfigSummary {
    /// `smtp` or `ses`.
    transport: String,
    /// The sender as configured.
    from: Option<String>,
    host: Option<String>,
    port: Option<u16>,
    tls: Option<String>,
    username: Option<String>,
    region: Option<String>,
    role_arn: Option<String>,
}

/// The instance's outgoing mail, effective now.
#[derive(Serialize, ToSchema)]
struct MailStatus {
    /// Where the effective configuration comes from: `off`, `config` (read-only) or `settings`.
    source: String,
    /// `off`, `smtp` or `ses`.
    transport: String,
    from_address: String,
    from_name: String,
    smtp: SmtpStatus,
    ses: SesStatus,
    vault: VaultStatus,
    /// The version of the saved settings; send it back as `expected_version`.
    version: i64,
    /// Present when `source` is `config`.
    config: Option<ConfigSummary>,
}

fn development(platform: &Platform) -> bool {
    platform.env_name == crate::config::DEVELOPMENT
}

fn not_found() -> ApiError {
    ApiError::from_code(ErrorCode::NotFound)
}

/// A member, an agent or any non-administrator sees nothing of these routes.
fn admin_only(cx: &Ctx) -> Result<(), ApiError> {
    require_admin(cx.principal()).map_err(|_| not_found())
}

fn saved_version(platform: &Platform) -> i64 {
    platform
        .settings
        .entry(MAIL_DELIVERY.name())
        .map_or(1, |entry| entry.version.get())
}

async fn status(platform: &Platform, cx: &Ctx) -> MailStatus {
    let source = source_of(&platform.mail, &platform.settings, development(platform));
    let vault = VaultStatus {
        available: platform.integrations.key_configured(),
        env_var: VAULT_ENV_VAR.to_owned(),
    };
    let version = saved_version(platform);
    if source == Source::Config {
        let snapshot = platform.mail.snapshot();
        let config = snapshot.config();
        let from = config.from_mailbox().ok().flatten();
        let transport = match config.transport {
            wrapt_mail::TransportKind::Ses => "ses",
            _ => "smtp",
        };
        let smtp = config.smtp.as_ref();
        let ses = config.ses.as_ref();
        return MailStatus {
            source: source.as_str().to_owned(),
            transport: transport.to_owned(),
            from_address: from
                .as_ref()
                .map(|m| m.address().to_owned())
                .unwrap_or_default(),
            from_name: from
                .as_ref()
                .and_then(|m| m.name().map(ToOwned::to_owned))
                .unwrap_or_default(),
            smtp: SmtpStatus {
                host: smtp.map(|s| s.host.clone()).unwrap_or_default(),
                port: smtp.map_or(587, |s| s.port),
                tls: smtp
                    .map_or(DeliveryTls::Starttls, |s| s.tls.into())
                    .as_str()
                    .to_owned(),
                username: smtp.and_then(|s| s.username.clone()),
                password_set: smtp.is_some_and(|s| s.password.is_some()),
            },
            ses: SesStatus {
                region: ses.map(|s| s.region.clone()).unwrap_or_default(),
                role_arn: ses.and_then(|s| s.role_arn.clone()),
            },
            vault,
            version,
            config: Some(ConfigSummary {
                transport: transport.to_owned(),
                from: config.from.clone(),
                host: smtp.map(|s| s.host.clone()),
                port: smtp.map(|s| s.port),
                tls: smtp.map(|s| DeliveryTls::from(s.tls).as_str().to_owned()),
                username: smtp.and_then(|s| s.username.clone()),
                region: ses.map(|s| s.region.clone()),
                role_arn: ses.and_then(|s| s.role_arn.clone()),
            }),
        };
    }
    let saved = platform.settings.get(&MAIL_DELIVERY);
    let password_set = match saved.smtp.password_ref.as_deref() {
        Some(reference) => platform
            .mail_secrets()
            .exists(cx, reference)
            .await
            .unwrap_or(false),
        None => false,
    };
    // `off` shows the saved fields too: they are the form's starting point.
    let transport = if source == Source::Off {
        DeliveryTransport::Off
    } else {
        saved.transport
    };
    MailStatus {
        source: source.as_str().to_owned(),
        transport: transport.as_str().to_owned(),
        from_address: saved.from_address,
        from_name: saved.from_name,
        smtp: SmtpStatus {
            host: saved.smtp.host,
            port: saved.smtp.port,
            tls: saved.smtp.tls.as_str().to_owned(),
            username: saved.smtp.username,
            password_set,
        },
        ses: SesStatus {
            region: saved.ses.region,
            role_arn: saved.ses.role_arn,
        },
        vault,
        version,
        config: None,
    }
}

/// The instance's outgoing mail. Administrators only; secrets appear only as flags.
#[utoipa::path(get, path = "/admin/mail", operation_id = "admin_mail_get", tag = "mail_delivery",
    responses((status = 200, description = "The effective mail delivery", body = MailStatus),
    (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 404, description = "Not an administrator", body = Problem, content_type = "application/problem+json")))]
async fn admin_mail_get(
    State(st): State<MailRoutes>,
    cx: Ctx,
) -> Result<Json<MailStatus>, ApiError> {
    admin_only(&cx)?;
    Ok(Json(status(&st.platform, &cx).await))
}

// ------------------------------------------------------------------ save

/// The SMTP part of a save: each field optional, `username` clearable with `null`.
#[derive(Deserialize, ToSchema, garde::Validate)]
#[serde(deny_unknown_fields)]
struct SmtpPatch {
    #[garde(skip)]
    host: Option<String>,
    #[garde(skip)]
    port: Option<u16>,
    #[garde(skip)]
    tls: Option<DeliveryTls>,
    /// `null` removes the username.
    #[serde(default, deserialize_with = "wrapt_http::merge_patch::double_option")]
    #[garde(skip)]
    #[schema(value_type = Option<String>)]
    username: Option<Option<String>>,
}

/// The SES part of a save.
#[derive(Deserialize, ToSchema, garde::Validate)]
#[serde(deny_unknown_fields)]
struct SesPatch {
    #[garde(skip)]
    region: Option<String>,
    /// `null` removes the role.
    #[serde(default, deserialize_with = "wrapt_http::merge_patch::double_option")]
    #[garde(skip)]
    #[schema(value_type = Option<String>)]
    role_arn: Option<Option<String>>,
}

/// A merge-patch of the saved delivery settings, with the write-only password.
#[derive(Deserialize, ToSchema, garde::Validate)]
#[serde(deny_unknown_fields)]
struct MailPatch {
    /// The version from the last read; a different one is refused (`412`).
    #[garde(skip)]
    expected_version: i64,
    #[garde(skip)]
    transport: Option<DeliveryTransport>,
    #[garde(skip)]
    from_address: Option<String>,
    #[garde(skip)]
    from_name: Option<String>,
    #[garde(skip)]
    smtp: Option<SmtpPatch>,
    #[garde(skip)]
    ses: Option<SesPatch>,
    /// The new SMTP password. Stored in the vault, never returned.
    #[garde(skip)]
    #[schema(format = "password", value_type = Option<String>)]
    smtp_password: Option<String>,
    /// Removes the stored password.
    #[garde(skip)]
    clear_smtp_password: Option<bool>,
}

fn invalid(pointer: &str, message: &str) -> ApiError {
    ApiError::from_code(ErrorCode::ValidationFailed)
        .with_errors(vec![FieldError::new(pointer, "invalid", message)])
}

/// The saved settings after the patch's non-secret fields (the password fields are separate).
fn merged(current: &MailDelivery, patch: &MailPatch) -> MailDelivery {
    let mut next = current.clone();
    if let Some(transport) = patch.transport {
        next.transport = transport;
    }
    if let Some(address) = &patch.from_address {
        next.from_address.clone_from(address);
    }
    if let Some(name) = &patch.from_name {
        next.from_name.clone_from(name);
    }
    if let Some(smtp) = &patch.smtp {
        if let Some(host) = &smtp.host {
            next.smtp.host.clone_from(host);
        }
        if let Some(port) = smtp.port {
            next.smtp.port = port;
        }
        if let Some(tls) = smtp.tls {
            next.smtp.tls = tls;
        }
        if let Some(username) = &smtp.username {
            next.smtp.username = username.clone().filter(|u| !u.is_empty());
        }
    }
    if let Some(ses) = &patch.ses {
        if let Some(region) = &ses.region {
            next.ses.region.clone_from(region);
        }
        if let Some(role) = &ses.role_arn {
            next.ses.role_arn = role.clone().filter(|r| !r.is_empty());
        }
    }
    next
}

fn secrets_problem(error: IntegrationsError) -> ApiError {
    match error {
        IntegrationsError::KeyMissing => ApiError::from_code(ErrorCode::VaultUnavailable),
        other => other.into(),
    }
}

fn settings_problem(error: SettingsError) -> ApiError {
    match &error {
        SettingsError::Validation(errors) => {
            let errors: Vec<FieldError> = errors
                .iter()
                .map(|e| {
                    let pointer = e
                        .pointer
                        .strip_prefix("/value")
                        .unwrap_or(&e.pointer)
                        .to_owned();
                    FieldError::new(pointer, e.code.clone(), e.message.clone())
                })
                .collect();
            ApiError::from(error).with_errors(errors)
        }
        SettingsError::VersionConflict { current } => {
            let version = current.version.get();
            ApiError::from(error).with_extension("current_version", version)
        }
        _ => ApiError::from(error),
    }
}

/// Saves the instance's outgoing mail.
///
/// A merge-patch of the non-secret fields, an optional write-only `smtp_password` (or
/// `clear_smtp_password`) and the `expected_version` of the last read. The final state is
/// validated like the server configuration's `[mail]`; a password goes into the vault under a new
/// reference, the setting is written (version-checked), the mail service switches over with no
/// restart, and only then is the old reference deleted. A rejected save never changes the live
/// credentials. Administrators with a fresh browser sign-in only. While the server configuration
/// enables mail, every save is `409 mail_set_in_config`; with no encryption key a password is
/// `409 vault_unavailable`.
#[utoipa::path(patch, path = "/admin/mail", operation_id = "admin_mail_update", tag = "mail_delivery",
    params(("Idempotency-Key" = Option<String>, Header, description = "Optional; a retry replays the answer.")),
    request_body(content(
        (MailPatch = "application/merge-patch+json"),
        (MailPatch = "application/json"),
    )),
    responses((status = 200, description = "The saved, effective mail delivery", body = MailStatus),
    (status = 400, description = "Malformed request", body = Problem, content_type = "application/problem+json"),
    (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 403, description = "A recent browser sign-in is required", body = Problem, content_type = "application/problem+json"),
    (status = 404, description = "Not an administrator", body = Problem, content_type = "application/problem+json"),
    (status = 409, description = "mail_set_in_config or vault_unavailable", body = Problem, content_type = "application/problem+json"),
    (status = 412, description = "The settings changed since expected_version", body = Problem, content_type = "application/problem+json"),
    (status = 422, description = "A field is invalid for the final state", body = Problem, content_type = "application/problem+json")))]
async fn admin_mail_update(
    State(st): State<MailRoutes>,
    cx: Ctx,
    Json(body): Json<MailPatch>,
) -> Result<Json<MailStatus>, ApiError> {
    let platform = &st.platform;
    admin_only(&cx)?;
    require_step_up(cx.principal(), cx.now())?;
    let dev = development(platform);
    if source_of(&platform.mail, &platform.settings, dev) == Source::Config {
        return Err(ApiError::from_code(ErrorCode::MailSetInConfig));
    }
    if body.smtp_password.is_some() && body.clear_smtp_password == Some(true) {
        return Err(invalid(
            "/clear_smtp_password",
            "send a new password or clear it, not both",
        ));
    }
    let expected = Version::try_from(body.expected_version)
        .map_err(|_| invalid("/expected_version", "must be a version from the last read"))?;
    let password = body.smtp_password.as_deref();
    if let Some(value) = &body.smtp_password
        && (value.is_empty() || value.len() > MAIL_SECRET_MAX_BYTES)
    {
        return Err(invalid(
            "/smtp_password",
            "a password has 1 to 4096 bytes; use clear_smtp_password to remove it",
        ));
    }
    if password.is_some() && !platform.integrations.key_configured() {
        return Err(ApiError::from_code(ErrorCode::VaultUnavailable));
    }

    // The final state, validated whole.
    // Read from the database, not the process cache: another process may have rotated the
    // password since, and merging the cached value would republish a deleted reference.
    let view = platform
        .settings
        .view(&cx, MAIL_DELIVERY.name())
        .await
        .map_err(settings_problem)?;
    // A stale `expected_version` is refused by the version-checked write below, against the
    // same database row.
    let current: MailDelivery = serde_json::from_value(view.effective).unwrap_or_default();
    let old_ref = current.smtp.password_ref.clone();
    let mut next = merged(&current, &body);
    let new_ref = password.map(|_| uuid::Uuid::now_v7().simple().to_string());
    if let Some(reference) = &new_ref {
        next.smtp.password_ref = Some(reference.clone());
    } else if body.clear_smtp_password == Some(true) {
        next.smtp.password_ref = None;
    }
    let errors = problems(&next, next.smtp.password_ref.is_some(), dev);
    if !errors.is_empty() {
        return Err(ApiError::from_code(ErrorCode::ValidationFailed).with_errors(errors));
    }

    // The new secret first, under a reference nothing reads yet.
    let secrets = platform.mail_secrets();
    if let (Some(reference), Some(value)) = (&new_ref, password) {
        secrets
            .set(&cx, reference, SecretString::from(value.to_owned()))
            .await
            .map_err(secrets_problem)?;
    }
    // The version-checked guarded write publishes the pointer.
    let written = async {
        let token = GuardedWrite::for_key(MAIL_DELIVERY.name()).ok_or(SettingsError::NotFound)?;
        let value = serde_json::to_value(&next).map_err(|_| SettingsError::NotFound)?;
        platform
            .settings
            .write_guarded_checked(&cx, token, value, Some(expected))
            .await
    }
    .await;
    if let Err(error) = written {
        // Nothing published: the live reference is untouched, the new one is an orphan.
        if let Some(reference) = &new_ref
            && secrets.delete(&cx, reference).await.is_err()
        {
            tracing::warn!("a rejected mail save left an unused secret; it is never read");
        }
        return Err(settings_problem(error));
    }
    // The change is committed: switch over now. A failure here is retried by the mail service's
    // own refresh and must not turn a committed save into an error.
    if Resolver::for_platform(platform)
        .reconfigure(&platform.settings, &platform.mail)
        .await
        .is_err()
    {
        tracing::warn!(
            "the saved mail settings could not be applied yet; the next refresh retries"
        );
    }
    // Only now may the old reference go.
    if let Some(old) = old_ref
        && next.smtp.password_ref.as_deref() != Some(old.as_str())
        && secrets.delete(&cx, &old).await.is_err()
    {
        tracing::warn!("an old mail secret could not be deleted; it is never read");
    }
    Ok(Json(status(platform, &cx).await))
}

// ------------------------------------------------------------------ test

/// The closed outcome codes of a test message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum TestCode {
    AuthFailed,
    ConnectionRefused,
    Tls,
    Timeout,
    Rejected,
    MailOff,
    Unknown,
}

impl TestCode {
    const fn as_str(self) -> &'static str {
        match self {
            Self::AuthFailed => "auth_failed",
            Self::ConnectionRefused => "connection_refused",
            Self::Tls => "tls",
            Self::Timeout => "timeout",
            Self::Rejected => "rejected",
            Self::MailOff => "mail_off",
            Self::Unknown => "unknown",
        }
    }

    fn of_delivery(code: &str) -> Self {
        match code {
            mail_codes::AUTH => Self::AuthFailed,
            mail_codes::CONNECTION => Self::ConnectionRefused,
            mail_codes::TLS => Self::Tls,
            mail_codes::TIMEOUT => Self::Timeout,
            mail_codes::SMTP_REJECTED => Self::Rejected,
            mail_codes::MAIL_DISABLED => Self::MailOff,
            _ => Self::Unknown,
        }
    }

    fn of_error(error: &EmailError) -> Self {
        match error {
            EmailError::Disabled => Self::MailOff,
            EmailError::Transient { code } | EmailError::Rejected { code } => {
                Self::of_delivery(code)
            }
            _ => Self::Unknown,
        }
    }
}

/// The answer of a test message. No provider text, address or secret.
#[derive(Serialize, ToSchema)]
struct TestResult {
    ok: bool,
    /// Present when `ok` is false.
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<TestCode>,
}

/// The deadline of the route: eight seconds, and never above four fifths of the handler cap.
fn deadline(platform: &Platform) -> Duration {
    let cap = Duration::from_millis(platform.http.handler_timeout_ms);
    TEST_DEADLINE.min(cap.mul_f32(0.8))
}

async fn record_test(
    platform: &Platform,
    cx: &Ctx,
    source: Source,
    code: Option<TestCode>,
) -> Result<(), ApiError> {
    let outcome = if code.is_none() {
        AuditOutcome::Success
    } else {
        AuditOutcome::Failed
    };
    let mut draft = AuditDraft::new(AuditCategory::Security, "mail.delivery_tested", outcome)
        .details(json!({
            "outcome": if code.is_none() { "sent" } else { "failed" },
            "code": code.map(TestCode::as_str),
            "source": source.as_str(),
        }));
    draft.request_id = Some(cx.request_id());
    let mut tx = Tx::begin(&platform.db, wrapt_events::AUDIT_SCHEMA, cx).await?;
    wrapt_events::audit::record(&mut tx, draft).await?;
    tx.commit().await?;
    Ok(())
}

/// Sends a test message to you.
///
/// There is no input: the recipient is the signed-in administrator's own address, and the message
/// goes through the saved, effective configuration. The answer is `{ok: true}` or
/// `{ok: false, code}` with a closed code. Administrators with a fresh browser sign-in only (a
/// personal access token is refused). One test per administrator every 20 seconds and ten per
/// hour (`429` with `Retry-After`).
#[utoipa::path(post, path = "/admin/mail:test", operation_id = "admin_mail_test", tag = "mail_delivery",
    responses((status = 200, description = "Whether the test message was handed to the relay", body = TestResult),
    (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 403, description = "A recent browser sign-in is required", body = Problem, content_type = "application/problem+json"),
    (status = 404, description = "Not an administrator", body = Problem, content_type = "application/problem+json"),
    (status = 429, description = "Too many tests", body = Problem, content_type = "application/problem+json")))]
async fn admin_mail_test(
    State(st): State<MailRoutes>,
    cx: Ctx,
) -> Result<Json<TestResult>, ApiError> {
    let platform = &st.platform;
    admin_only(&cx)?;
    require_step_up(cx.principal(), cx.now())?;
    let user = cx.actor().user_id();
    if let Err(wait) = st
        .throttle
        .admit(user, platform.clock.now().as_microsecond())
    {
        return Err(ApiError::from_code(ErrorCode::RateLimited)
            .with_detail("A test message was sent just now; wait before the next one.")
            .with_header(RETRY_AFTER, HeaderValue::from(wait)));
    }
    // The saved state is what is tested: refresh it first (a no-op when `[mail]` is the source).
    let _ = Resolver::for_platform(platform)
        .reconfigure(&platform.settings, &platform.mail)
        .await;
    let source = source_of(&platform.mail, &platform.settings, development(platform));
    let admin = platform
        .identity
        .user(user)
        .await
        .map_err(|_| ApiError::from_code(ErrorCode::Internal))?
        .ok_or_else(not_found)?;
    let code = send_test(platform, &cx, &admin.email, &admin.display_name).await;
    record_test(platform, &cx, source, code).await?;
    Ok(Json(TestResult {
        ok: code.is_none(),
        code,
    }))
}

/// Sends the test template to `to`; `None` when the relay took it.
async fn send_test(platform: &Platform, cx: &Ctx, to: &str, name: &str) -> Option<TestCode> {
    if !platform.mail.is_enabled() {
        return Some(TestCode::MailOff);
    }
    let Ok(mailbox) = Mailbox::new(to, Some(name)).or_else(|_| Mailbox::new(to, None)) else {
        return Some(TestCode::Unknown);
    };
    let Ok(message) = EmailMessage::from_template(
        mailbox,
        &TestEmail {
            requested_by: name.to_owned(),
            app_origin: platform.http.app_origin.clone(),
        },
        format!("mail.test:{}", uuid::Uuid::now_v7()),
    ) else {
        return Some(TestCode::Unknown);
    };
    let sender = platform.mail.sender();
    match tokio::time::timeout(deadline(platform), sender.send(cx, message)).await {
        Err(_) => Some(TestCode::Timeout),
        Ok(Ok(Delivered { .. })) => None,
        Ok(Err(error)) => Some(TestCode::of_error(&error)),
    }
}
