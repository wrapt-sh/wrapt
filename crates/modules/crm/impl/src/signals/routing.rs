//! Who is told about a signal, and how many notices a day (CC5 D7).
//!
//! A `notify` signal goes to one person: the open deal's owner; for an unowned open deal the
//! pipeline lead; with no open deal the company owner; otherwise nobody. A `revenue` signal goes
//! only to a recipient who holds `dc:revenue` (ADR-0009). Each recipient gets the first
//! [`DAILY_CAP`] notices of a UTC day as items; later ones are folded into one item. The firing
//! transaction records the decision, emits `crm.signal.fired` and enqueues the durable delivery
//! job; the job raises the notice (see `delivery`).

use serde_json::{Map, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::principal::PrincipalKind;
use wrapt_core::{Ctx, id::UserId};
use wrapt_crm_api::{SignalFiredV1, SignalModule, SignalRuleKey, SignalSeverity};
use wrapt_db::Tx;
use wrapt_events::{AclSnapshot, Visibility as EventVisibility};
use wrapt_jobs::JobDraft;

use super::resolve::Resolved;
use super::{holds_revenue, render_text};
use crate::jobs::SIGNAL_DELIVER;
use crate::repo::{self, Which};
use crate::service::{Failure, Service, acl_snapshot, unavailable};

/// The notices a recipient gets as items per UTC day; the rest fold (ADR-0081 Decision 5).
pub(crate) const DAILY_CAP: i64 = 10;

/// How a notice reaches the Inbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Delivery {
    /// Its own item.
    Item,
    /// Counted in the day's folded item.
    Folded,
}

impl Delivery {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Item => "item",
            Self::Folded => "folded",
        }
    }
}

/// A signal that was just marked or written.
pub(super) struct Announce<'a> {
    pub(super) company: &'a Resolved,
    /// The timeline item (the signal id).
    pub(super) signal: Uuid,
    pub(super) rule: SignalRuleKey,
    pub(super) severity: SignalSeverity,
    pub(super) source: SignalModule,
    /// The item has the `revenue` data class: the event and the notice say nothing about it.
    pub(super) revenue: bool,
}

impl Service {
    /// The user to tell, or `None`.
    async fn recipient(
        &self,
        tx: &mut Tx,
        company: &Resolved,
        revenue: bool,
    ) -> Result<Option<Uuid>, Failure> {
        let deal = sqlx::query(
            "SELECT d.owner_id, p.lead_user_id FROM crm.deal d \
             JOIN crm.pipeline p ON p.id = d.pipeline_id \
             WHERE d.company_id = $1 AND d.status = 'open' AND d.deleted_at IS NULL \
             ORDER BY d.created_at, d.id LIMIT 1",
        )
        .bind(company.id)
        .fetch_optional(&mut **tx)
        .await?;
        let chosen: Option<Uuid> = match deal {
            Some(row) => {
                let owner: Option<Uuid> = row.try_get("owner_id")?;
                match owner {
                    Some(owner) => Some(owner),
                    None => row.try_get("lead_user_id")?,
                }
            }
            None => {
                sqlx::query_scalar("SELECT owner_id FROM crm.company WHERE id = $1")
                    .bind(company.id)
                    .fetch_one(&mut **tx)
                    .await?
            }
        };
        let Some(user) = chosen else { return Ok(None) };
        // An inactive user gets nothing; a revenue signal needs the class, read now.
        let principal = self
            .deps
            .identity
            .principal_for(UserId::from_uuid(user), PrincipalKind::Session)
            .await
            .map_err(unavailable)?;
        Ok(principal
            .filter(|p| !revenue || holds_revenue(p))
            .map(|_| user))
    }

    /// Counts the notice against the recipient's day and says how to deliver it.
    async fn count_delivery(
        &self,
        tx: &mut Tx,
        recipient: Uuid,
        day: wrapt_core::Date,
    ) -> Result<Delivery, Failure> {
        sqlx::query(
            "INSERT INTO crm.signal_delivery (recipient, day) VALUES ($1, $2) \
             ON CONFLICT DO NOTHING",
        )
        .bind(recipient)
        .bind(day)
        .execute(&mut **tx)
        .await?;
        let delivered: i64 = sqlx::query_scalar(
            "SELECT delivered FROM crm.signal_delivery WHERE recipient = $1 AND day = $2 \
             FOR UPDATE",
        )
        .bind(recipient)
        .bind(day)
        .fetch_one(&mut **tx)
        .await?;
        let (delivery, column) = if delivered < DAILY_CAP {
            (Delivery::Item, "delivered")
        } else {
            (Delivery::Folded, "folded")
        };
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE crm.signal_delivery SET {column} = {column} + 1 \
             WHERE recipient = $1 AND day = $2"
        )))
        .bind(recipient)
        .bind(day)
        .execute(&mut **tx)
        .await?;
        Ok(delivery)
    }

    /// Routes a fired signal: recipient and cap, the `crm.signal.fired` event and, for a
    /// recipient, the delivery job, all in the firing transaction.
    pub(super) async fn announce(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        a: Announce<'_>,
    ) -> Result<(), Failure> {
        let recipient = if a.severity == SignalSeverity::Notify {
            self.recipient(tx, a.company, a.revenue).await?
        } else {
            None
        };
        let day = wrapt_core::Date::from_jiff(
            self.deps
                .clock
                .now()
                .as_jiff()
                .to_zoned(jiff::tz::TimeZone::UTC)
                .date(),
        )
        .map_err(unavailable)?;
        let delivery = match recipient {
            Some(user) => Some(self.count_delivery(tx, user, day).await?),
            None => None,
        };
        // The event sits under the company's ACL. A revenue signal, or one governed by another
        // entity (an experiment), may be wider than its source allows, so its event carries
        // neither rule, severity nor text (reviews B2, CC5a B1).
        let row = sqlx::query(
            "SELECT kind, payload, visibility_entity_id FROM crm.timeline_item WHERE id = $1",
        )
        .bind(a.signal)
        .fetch_one(&mut **tx)
        .await?;
        let neutral = a.revenue || row.try_get::<Uuid, _>("visibility_entity_id")? != a.company.id;
        let text = if neutral {
            None
        } else {
            let kind: String = row.try_get("kind")?;
            Some(
                render_text(&kind, &row.try_get("payload")?)
                    .unwrap_or_else(|| "New signal".to_owned()),
            )
        };
        let company =
            repo::read_company(tx, cx.principal(), Which::Id(a.company.id), false, false).await?;
        let payload = SignalFiredV1 {
            signal_id: a.signal,
            company: a.company.key.clone(),
            source: a.source,
            recipient,
            rule: (!neutral).then_some(a.rule),
            severity: (!neutral).then_some(a.severity),
            text,
        };
        let acl: AclSnapshot = acl_snapshot(&company.guard())?;
        // The ACL of the company decides who sees the event; the payload holds nothing the
        // company's readers may not know.
        debug_assert!(matches!(
            acl.visibility,
            EventVisibility::Org | EventVisibility::Restricted
        ));
        self.emit(
            tx,
            "crm.signal.fired",
            &company.key(),
            company.id,
            company.version,
            &payload,
            acl,
            Map::new(),
        )
        .await?;
        if let (Some(user), Some(delivery)) = (recipient, delivery) {
            let jobs = self
                .deps
                .jobs
                .get()
                .ok_or_else(|| Failure::Error(unavailable("jobs")))?;
            jobs.enqueue(
                tx,
                JobDraft::new(
                    SIGNAL_DELIVER,
                    &json!({
                        "signal_id": a.signal, "recipient": user,
                        "delivery": delivery.as_str(), "day": day,
                    }),
                )
                .unique_key(&format!("deliver:{}", a.signal)),
            )
            .await
            .map_err(|e| Failure::Error(unavailable(e)))?;
        }
        Ok(())
    }
}
