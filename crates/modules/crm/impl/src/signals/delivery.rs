//! The Inbox side of a signal (CC5 D7, D9): the durable delivery and resolve jobs' work.
//!
//! * Delivery raises the notice through `InboxService::raise` (dedupe key = the signal id), then
//!   reads the signal again and resolves the notice if it was acknowledged meanwhile. A signal
//!   acknowledged before delivery raises nothing. Both orders converge.
//! * A notice of a `revenue` signal says only "<company>: new revenue signal": the Inbox checks
//!   the company's ACL, not the data class, so the notice must hold nothing restricted.
//! * Notices over the daily cap are one folded item per day ("N more signals today").
//! * Resolving is retried until the Inbox answers.

use sqlx::Row;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::{Ctx, Date};
use wrapt_shell_api::{InboxDraft, PrimaryAction};

use super::{REVENUE_CLASS, render_text};
use crate::SCHEMA;
use crate::inbox::{SIGNAL, SIGNAL_FOLDED};
use crate::service::{Failure, Service, unavailable};

const TITLE_MAX: usize = 300;

/// What delivery needs to know about a signal.
struct Notice {
    title: String,
    company_ref: String,
    acknowledged: bool,
}

fn clip(text: String) -> String {
    if text.chars().count() <= TITLE_MAX {
        text
    } else {
        let cut: String = text.chars().take(TITLE_MAX - 1).collect();
        format!("{cut}\u{2026}")
    }
}

impl Service {
    async fn notice(&self, cx: &Ctx, signal: Uuid) -> Result<Option<Notice>, Failure> {
        let mut tx = wrapt_db::Tx::begin(&self.deps.db, SCHEMA, cx).await?;
        let row = sqlx::query(
            "SELECT t.kind, t.payload, t.data_class, t.acknowledged_at, c.number, c.name \
             FROM crm.timeline_item t JOIN crm.company c ON c.id = t.company_id \
             WHERE t.id = $1 AND t.signal_rule_key IS NOT NULL \
               AND c.deleted_at IS NULL AND c.status = 'active'",
        )
        .bind(signal)
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        let Some(row) = row else { return Ok(None) };
        let name: String = row.try_get("name")?;
        let class: Option<String> = row.try_get("data_class")?;
        let title = if class.as_deref() == Some(REVENUE_CLASS) {
            format!("{name}: new revenue signal")
        } else {
            let kind: String = row.try_get("kind")?;
            let text =
                render_text(&kind, &row.try_get("payload")?).unwrap_or_else(|| "New signal".into());
            format!("{name}: {text}")
        };
        Ok(Some(Notice {
            title: clip(title),
            company_ref: format!("C-{}", row.try_get::<i64, _>("number")?),
            acknowledged: row
                .try_get::<Option<wrapt_core::Timestamp>, _>("acknowledged_at")?
                .is_some(),
        }))
    }

    async fn folded_today(&self, cx: &Ctx, recipient: Uuid, day: Date) -> Result<i64, Failure> {
        let mut tx = wrapt_db::Tx::begin(&self.deps.db, SCHEMA, cx).await?;
        let folded: Option<i64> = sqlx::query_scalar(
            "SELECT folded FROM crm.signal_delivery WHERE recipient = $1 AND day = $2",
        )
        .bind(recipient)
        .bind(day)
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(folded.unwrap_or(0))
    }

    /// Raises the notice of `signal` for `recipient`. `delivery` is `item` or `folded`.
    pub(crate) async fn deliver_signal(
        &self,
        cx: &Ctx,
        signal: Uuid,
        recipient: Option<Uuid>,
        delivery: Option<&str>,
        day: Option<Date>,
    ) -> Result<(), Failure> {
        let (Some(recipient), Some(delivery)) = (recipient, delivery) else {
            return Ok(());
        };
        let Some(notice) = self.notice(cx, signal).await? else {
            return Ok(());
        };
        let shell = self
            .deps
            .inbox
            .get()
            .ok_or_else(|| Failure::Error(unavailable("inbox")))?;
        let recipients = vec![UserId::from_uuid(recipient)];
        if delivery == "folded" {
            let day = day.ok_or_else(|| Failure::Error(unavailable("day")))?;
            let count = self.folded_today(cx, recipient, day).await?;
            let draft = InboxDraft {
                project_id: None,
                type_id: SIGNAL_FOLDED.to_owned(),
                recipients,
                subject_ref: None,
                source_ref: None,
                title: format!("{count} more signals today"),
                body_md: String::new(),
                due_at: None,
                group_vars: std::collections::BTreeMap::new(),
                primary_action: PrimaryAction::Open,
                dedupe_key: Some(format!("folded:{day}")),
                test: false,
            };
            shell
                .raise(cx, draft)
                .await
                .map_err(|e| Failure::Error(unavailable(e)))?;
            return Ok(());
        }
        if notice.acknowledged {
            return Ok(());
        }
        let draft = InboxDraft {
            project_id: None,
            type_id: SIGNAL.to_owned(),
            recipients,
            subject_ref: notice.company_ref.parse().ok(),
            source_ref: None,
            title: notice.title,
            body_md: String::new(),
            due_at: None,
            group_vars: std::collections::BTreeMap::new(),
            primary_action: PrimaryAction::Open,
            dedupe_key: Some(signal.to_string()),
            test: false,
        };
        shell
            .raise(cx, draft)
            .await
            .map_err(|e| Failure::Error(unavailable(e)))?;
        // Acknowledged while the notice was being raised: take it back.
        if self
            .notice(cx, signal)
            .await?
            .is_some_and(|n| n.acknowledged)
        {
            self.resolve_signal_notice(cx, signal).await?;
        }
        Ok(())
    }

    /// Resolves the notice of `signal`; the jobs crate retries a failure.
    pub(crate) async fn resolve_signal_notice(
        &self,
        cx: &Ctx,
        signal: Uuid,
    ) -> Result<(), Failure> {
        let shell = self
            .deps
            .inbox
            .get()
            .ok_or_else(|| Failure::Error(unavailable("inbox")))?;
        shell
            .resolve(cx, SIGNAL, &signal.to_string())
            .await
            .map_err(|e| Failure::Error(unavailable(e)))?;
        Ok(())
    }
}
