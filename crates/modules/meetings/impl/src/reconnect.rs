//! The "Reconnect Google to attach your Meet recordings" prompt (plan D6, SHL-FR-85).
//!
//! Google's granular consent lets a person untick the Meet and Drive scopes, and calendars keep
//! working without them, so the connection stays `active`. Once a day, a person whose active
//! Google connection lacks either scope is asked once (`user_pref.reconnect_google_prompted_at`)
//! through the Inbox item `meetings.reconnect_google`, which points at My connections. The item
//! ends when `integrations.connection.connected` arrives for that person's Google connection
//! and its granted scopes include both (`calendar_connected_consumer`).
//!
//! The daily job is its own schedule, `meetings.reconnect_google` at 03:17 UTC, rather than a
//! step of the 30-minute recordings sweep.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_db::Tx;
use wrapt_integrations_api::dto::{ScopeKind, Status};
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};
use wrapt_shell_api::{InboxDraft, PrimaryAction};

use crate::SCHEMA;
use crate::deps::MeetingsDeps;
use crate::failure::Failure;
use crate::settings::ensure_enabled;

/// The job kind.
pub const RECONNECT_GOOGLE_KIND: &str = "meetings.reconnect_google";
/// The Inbox type.
pub use crate::inbox::RECONNECT_GOOGLE_TYPE;

/// The Meet scope a recording needs.
pub const MEET_SCOPE: &str = "https://www.googleapis.com/auth/meetings.space.readonly";
/// The Drive scope a Meet recording is downloaded with.
pub const DRIVE_MEET_SCOPE: &str = "https://www.googleapis.com/auth/drive.meet.readonly";

/// The Inbox dedupe key of one person's prompt.
#[must_use]
pub fn dedupe_key(user: Uuid) -> String {
    format!("reconnect:{user}")
}

/// Whether the granted scopes include both the Meet and the Drive scope.
#[must_use]
pub fn has_recording_scopes(granted: &[String]) -> bool {
    [MEET_SCOPE, DRIVE_MEET_SCOPE]
        .iter()
        .all(|scope| granted.iter().any(|g| g == scope))
}

struct Reconnect(MeetingsDeps);

impl JobHandler for Reconnect {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let cx = Ctx::system(RECONNECT_GOOGLE_KIND, self.0.clock.clone());
            if ensure_enabled(&self.0.settings, cx.principal()).is_err() {
                return Ok(());
            }
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = prompt(&self.0, &cx) => result.map_err(|e| e.job_error()),
            }
        })
    }
}

/// `meetings.reconnect_google`: the daily pass that raises the reconnect prompts.
#[must_use]
pub fn reconnect_google_job(deps: MeetingsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: RECONNECT_GOOGLE_KIND,
            queue: "maintenance",
            max_attempts: 3,
            timeout: Duration::from_secs(5 * 60),
            critical: false,
        },
        Arc::new(Reconnect(deps)),
    )
}

/// Daily at 03:17 UTC, catching up once after a missed fire.
#[must_use]
pub fn reconnect_google_schedule() -> StaticSchedule {
    StaticSchedule {
        name: RECONNECT_GOOGLE_KIND,
        cron: "17 3 * * *",
        timezone: "UTC",
        kind: RECONNECT_GOOGLE_KIND,
        args: serde_json::json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}

async fn prompt(deps: &MeetingsDeps, cx: &Ctx) -> Result<(), Failure> {
    let Some(inbox) = deps.inbox.get() else {
        tracing::warn!("the reconnect prompts were not raised: the inbox is not bound");
        return Ok(());
    };
    let connections = deps
        .integrations
        .list_connections(cx)
        .await
        .map_err(|_| Failure::Invalid("the connections are not readable"))?;
    let mut asked: Vec<UserId> = Vec::new();
    for c in connections.iter().filter(|c| {
        c.provider == "google"
            && c.scope_kind == ScopeKind::User
            && c.status == Status::Active
            && !has_recording_scopes(&c.granted_scopes)
    }) {
        let Some(owner) = c.owner.as_ref().map(|o| o.id) else {
            continue;
        };
        if asked.contains(&owner) {
            continue;
        }
        asked.push(owner);
        let user = owner.as_uuid();
        // Claim the person first: only the run that sets the mark raises the item.
        let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
        crate::fence::ensure_open(&mut tx).await?;
        let claimed: Option<Uuid> = sqlx::query_scalar(
            "INSERT INTO meetings.user_pref (user_id, reconnect_google_prompted_at, updated_at) \
             VALUES ($1, $2, $2) \
             ON CONFLICT (user_id) DO UPDATE SET \
               reconnect_google_prompted_at = EXCLUDED.reconnect_google_prompted_at, \
               updated_at = EXCLUDED.updated_at \
             WHERE meetings.user_pref.reconnect_google_prompted_at IS NULL \
             RETURNING user_id",
        )
        .bind(user)
        .bind(cx.now())
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        if claimed.is_none() {
            continue;
        }
        let draft = InboxDraft {
            project_id: None,
            type_id: RECONNECT_GOOGLE_TYPE.to_owned(),
            recipients: vec![owner],
            subject_ref: None,
            source_ref: Some(c.id.as_uuid().to_string()),
            title: "Reconnect Google to attach your Meet recordings".to_owned(),
            body_md: "Your Google Calendar works, but Wrapt was not allowed to read Meet \
                      recordings and the Drive files they are saved in. Reconnect Google at \
                      /settings/connections and keep the Meet and Drive permissions ticked, and \
                      the recordings of your meetings are attached to them."
                .to_owned(),
            due_at: None,
            group_vars: [("user".to_owned(), user.to_string())].into(),
            primary_action: PrimaryAction::Open,
            dedupe_key: Some(dedupe_key(user)),
            test: false,
        };
        if let Err(e) = inbox.raise(cx, draft).await {
            // Ask again tomorrow.
            tracing::warn!(error = %e, "a reconnect prompt was not raised");
            let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
            crate::fence::ensure_open(&mut tx).await?;
            sqlx::query(
                "UPDATE meetings.user_pref SET reconnect_google_prompted_at = NULL WHERE user_id = $1",
            )
            .bind(user)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
        }
    }
    Ok(())
}
