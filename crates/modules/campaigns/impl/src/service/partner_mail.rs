//! The partner history entry for a mail sent from Wrapt (ML1b, plan Task 14): the
//! [`PartnerMailLog`] port Outreach calls. One `mail_sent` entry per receipt and partner, written
//! by the system actor on behalf of the sender, naming the sender and never the subject.

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_campaigns_api::{CampaignsError, PartnerEventKind, PartnerMailLog};
use wrapt_core::id::UserId;
use wrapt_core::{Ctx, Timestamp};

use super::{Failure, Service, unavailable};

impl Service {
    async fn record_mail(
        &self,
        cx: &Ctx,
        partner: Uuid,
        sender: UserId,
        at: Timestamp,
        receipt_id: Uuid,
    ) -> Result<bool, Failure> {
        let names = self.user_refs([sender.as_uuid()]).await?;
        let name = names
            .get(&sender.as_uuid())
            .map(|u| u.name.clone())
            .ok_or_else(|| unavailable("user"))?;
        let mut tx = self.begin(cx).await?;
        let known: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM campaigns.partner WHERE id = $1)")
                .bind(partner)
                .fetch_one(&mut *tx)
                .await?;
        if !known {
            tx.rollback().await.map_err(Failure::from)?;
            return Ok(false);
        }
        let detail = format!("Mail sent by {name}");
        let written = sqlx::query(
            "INSERT INTO campaigns.partner_event (id, partner_id, at, actor_id, by_agent, kind, \
             detail, receipt_id) VALUES ($1, $2, $3, $4, false, $5, $6, $7) \
             ON CONFLICT (partner_id, receipt_id) WHERE receipt_id IS NOT NULL DO NOTHING",
        )
        .bind(Uuid::now_v7())
        .bind(partner)
        .bind(at)
        .bind(sender.as_uuid())
        .bind(PartnerEventKind::MailSent.as_str())
        .bind(detail.chars().take(1000).collect::<String>())
        .bind(receipt_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await.map_err(Failure::from)?;
        Ok(written > 0)
    }
}

#[async_trait]
impl PartnerMailLog for Service {
    async fn record(
        &self,
        cx: &Ctx,
        partner: Uuid,
        sender: UserId,
        at: Timestamp,
        receipt_id: Uuid,
    ) -> Result<bool, CampaignsError> {
        Ok(self
            .record_mail(cx, partner, sender, at, receipt_id)
            .await?)
    }
}
