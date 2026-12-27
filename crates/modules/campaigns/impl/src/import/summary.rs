//! The reads of the ad-import screens that need the campaign (CM6d, ADR-0108 sections 5 and 6):
//! `GET /campaigns/{key}/import` and `GET /campaigns/import/connectors`.
//!
//! Spend per platform is the sum of the campaign's imported `spend_entry` rows (linked to their
//! day by `ad_spend_day_key`), the same rows the Spend total counts, so a parent campaign whose
//! ad set is mapped elsewhere already has that ad set taken out. Impressions and clicks come from
//! the current days with the same remainder rule the importer applies to money. Reach is read
//! per object and never summed, and a parent object whose ad set is mapped to another campaign
//! reports no reach for this campaign.

use std::collections::{BTreeMap, BTreeSet};

use sqlx::Row;
use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_campaigns_api::{
    AdConnectorInfo, AdConnectorList, CampaignImport, CampaignsError, ImportOverlap, ImportReach,
    ImportSource, Money,
};
use wrapt_core::{Ctx, Date};

use super::apply::channel_of;
use crate::repo;
use crate::service::{Failure, Service, require_row};

/// The ranks of an account status for "worst of": the highest rank is shown.
fn severity(status: &str) -> u8 {
    match status {
        "needs_reauth" => 5,
        "unavailable" => 4,
        "blocked_currency" => 3,
        "needs_setup" => 2,
        "off" => 1,
        _ => 0,
    }
}

#[derive(Default)]
struct Draft {
    spend: i64,
    impressions: i64,
    clicks: i64,
    first_day: Option<Date>,
    objects: i64,
    pending: i64,
    /// Per feeding account: the latest completed run's last day.
    covered: Vec<Option<Date>>,
    stale: Option<Date>,
    status: &'static str,
}

impl Service {
    /// What the import contributes to one campaign: people only, read access to the campaign.
    pub(crate) async fn import_summary_in(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<CampaignImport, Failure> {
        self.import_access(cx, Action::Read)?;
        let which = repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        let mut tx = self.begin_read(cx).await?;
        let row = repo::read_campaign(&mut tx, cx.principal(), which, false).await?;
        require_row(cx, Action::Read, &row.guard())?;
        let company = self.company_currency(row.guard().project).await?;
        let campaign = row.id;
        let mut drafts: BTreeMap<String, Draft> = BTreeMap::new();

        // The accounts that feed the campaign: through a mapping, or through an imported entry
        // that stays after the object was moved away.
        let accounts = sqlx::query(
            "WITH feed AS (SELECT m.platform_object_id AS obj FROM campaigns.ad_mapping m \
               WHERE m.campaign_id = $1 \
               UNION SELECT split_part(e.ad_spend_day_key, ':', 1)::uuid FROM campaigns.spend_entry e \
               WHERE e.campaign_id = $1 AND e.source = 'import' AND e.ad_spend_day_key IS NOT NULL) \
             SELECT DISTINCT a.id, a.platform, a.status, \
               (a.last_success_at AT TIME ZONE 'UTC')::date AS last_success, \
               (SELECT max(r.window_to) FROM campaigns.import_run r \
                 WHERE r.ad_account_id = a.id AND r.status = 'completed') AS covered \
             FROM feed f JOIN campaigns.platform_object o ON o.id = f.obj \
             JOIN campaigns.ad_account a ON a.id = o.ad_account_id ORDER BY a.platform, a.id",
        )
        .bind(campaign)
        .fetch_all(&mut *tx)
        .await?;
        for r in &accounts {
            let platform: String = r.try_get("platform")?;
            let status: String = r.try_get("status")?;
            let last: Option<Date> = r.try_get("last_success")?;
            let covered: Option<Date> = r.try_get("covered")?;
            let d = drafts.entry(platform).or_default();
            d.covered.push(covered);
            let rank = severity(&status);
            if rank >= severity(d.status) {
                d.status = match status.as_str() {
                    "needs_reauth" => "needs_reauth",
                    "unavailable" => "unavailable",
                    "blocked_currency" => "blocked_currency",
                    "needs_setup" => "needs_setup",
                    "off" => "off",
                    _ => "active",
                };
            }
            if matches!(status.as_str(), "needs_reauth" | "unavailable")
                && let Some(last) = last
            {
                d.stale = Some(d.stale.map_or(last, |s| s.min(last)));
            }
        }

        let objects = sqlx::query(
            "SELECT a.platform, count(*)::bigint AS n FROM campaigns.ad_mapping m \
             JOIN campaigns.platform_object o ON o.id = m.platform_object_id \
             JOIN campaigns.ad_account a ON a.id = o.ad_account_id \
             WHERE m.campaign_id = $1 GROUP BY a.platform",
        )
        .bind(campaign)
        .fetch_all(&mut *tx)
        .await?;
        for r in &objects {
            let platform: String = r.try_get("platform")?;
            drafts.entry(platform).or_default().objects = r.try_get("n")?;
        }

        let spend = sqlx::query(
            "SELECT a.platform, sum(e.amount_minor)::bigint AS amount \
             FROM campaigns.spend_entry e \
             JOIN campaigns.platform_object o ON o.id = split_part(e.ad_spend_day_key, ':', 1)::uuid \
             JOIN campaigns.ad_account a ON a.id = o.ad_account_id \
             WHERE e.campaign_id = $1 AND e.source = 'import' AND e.currency = $2 \
             AND e.ad_spend_day_key IS NOT NULL GROUP BY a.platform",
        )
        .bind(campaign)
        .bind(&company)
        .fetch_all(&mut *tx)
        .await?;
        for r in &spend {
            let platform: String = r.try_get("platform")?;
            drafts.entry(platform).or_default().spend = r.try_get("amount")?;
        }

        // Current days of the objects mapped here; a campaign object is worth its day minus its
        // mapped ad sets of that day (the importer's remainder rule), an ad set its own day.
        let days = sqlx::query(
            "SELECT platform, \
               COALESCE(sum(eff_imp), 0)::bigint AS impressions, COALESCE(sum(eff_clk), 0)::bigint AS clicks, \
               min(date) FILTER (WHERE eff_amt > 0 OR eff_imp > 0 OR eff_clk > 0) AS first_day, \
               count(*) FILTER (WHERE campaign_frozen AND eff_amt <> COALESCE(entry_amt, 0))::bigint AS pending \
             FROM (SELECT a.platform, d.date, d.campaign_frozen, \
                 CASE WHEN o.kind = 'campaign' THEN GREATEST(d.amount_minor - COALESCE(ch.amt, 0), 0) ELSE d.amount_minor END AS eff_amt, \
                 CASE WHEN o.kind = 'campaign' THEN GREATEST(d.impressions - COALESCE(ch.imp, 0), 0) ELSE d.impressions END AS eff_imp, \
                 CASE WHEN o.kind = 'campaign' THEN GREATEST(d.clicks - COALESCE(ch.clk, 0), 0) ELSE d.clicks END AS eff_clk, \
                 (SELECT e.amount_minor FROM campaigns.spend_entry e \
                   WHERE e.ad_spend_day_key = o.id::text || ':' || d.date::text AND e.campaign_id = $1) AS entry_amt \
               FROM campaigns.ad_mapping m \
               JOIN campaigns.platform_object o ON o.id = m.platform_object_id \
               JOIN campaigns.ad_account a ON a.id = o.ad_account_id \
               JOIN campaigns.ad_spend_day d ON d.platform_object_id = o.id AND d.superseded_at IS NULL \
               LEFT JOIN LATERAL (SELECT sum(c2.amount_minor) AS amt, sum(c2.impressions) AS imp, sum(c2.clicks) AS clk \
                   FROM campaigns.platform_object k \
                   JOIN campaigns.ad_mapping mk ON mk.platform_object_id = k.id \
                   JOIN campaigns.ad_spend_day c2 ON c2.platform_object_id = k.id AND c2.date = d.date AND c2.superseded_at IS NULL \
                   WHERE k.parent_id = o.id) ch ON o.kind = 'campaign' \
               WHERE m.campaign_id = $1) x GROUP BY platform",
        )
        .bind(campaign)
        .fetch_all(&mut *tx)
        .await?;
        for r in &days {
            let platform: String = r.try_get("platform")?;
            let d = drafts.entry(platform).or_default();
            d.impressions = r.try_get("impressions")?;
            d.clicks = r.try_get("clicks")?;
            d.first_day = r.try_get("first_day")?;
            d.pending = r.try_get("pending")?;
        }

        // Reach is never summed and windows are not additive: per object, the latest window that
        // starts on the campaign's current start and does not pass its end (the importer asks for
        // exactly that range, and supersedes only an identical one).
        let reach_rows = sqlx::query(
            "SELECT a.platform, o.name, o.kind, w.window_from, w.window_to, w.reach, w.approximate, \
               (o.kind = 'campaign' AND EXISTS (SELECT 1 FROM campaigns.platform_object k \
                  JOIN campaigns.ad_mapping mk ON mk.platform_object_id = k.id \
                  WHERE k.parent_id = o.id AND mk.campaign_id <> m.campaign_id)) AS overridden \
             FROM campaigns.ad_mapping m \
             JOIN campaigns.platform_object o ON o.id = m.platform_object_id \
             JOIN campaigns.ad_account a ON a.id = o.ad_account_id \
             JOIN campaigns.campaign c ON c.id = m.campaign_id \
             JOIN LATERAL (SELECT w0.window_from, w0.window_to, w0.reach, w0.approximate \
                 FROM campaigns.ad_reach_window w0 \
                 WHERE w0.platform_object_id = o.id AND w0.superseded_at IS NULL \
                 AND w0.window_from = c.start_date AND (c.end_date IS NULL OR w0.window_to <= c.end_date) \
                 ORDER BY w0.window_to DESC, w0.created_at DESC, w0.id DESC LIMIT 1) w ON true \
             WHERE m.campaign_id = $1 \
             ORDER BY a.platform, o.name, o.id",
        )
        .bind(campaign)
        .fetch_all(&mut *tx)
        .await?;
        let mut reach = Vec::with_capacity(reach_rows.len());
        for r in &reach_rows {
            let overridden: bool = r.try_get("overridden")?;
            reach.push(ImportReach {
                platform: r.try_get("platform")?,
                object: r.try_get("name")?,
                kind: r.try_get("kind")?,
                window_from: r.try_get("window_from")?,
                window_to: r.try_get("window_to")?,
                reach: if overridden { 0 } else { r.try_get("reach")? },
                approximate: r.try_get("approximate")?,
                available: !overridden,
                reason: overridden.then(|| "ad_set_override".to_owned()),
            });
        }

        // Hand entries on a platform's imported day, for the "counted twice?" notice.
        let imported_days = sqlx::query(
            "SELECT DISTINCT a.platform, e.spent_on FROM campaigns.spend_entry e \
             JOIN campaigns.platform_object o ON o.id = split_part(e.ad_spend_day_key, ':', 1)::uuid \
             JOIN campaigns.ad_account a ON a.id = o.ad_account_id \
             WHERE e.campaign_id = $1 AND e.source = 'import' AND e.amount_minor > 0 \
             AND e.ad_spend_day_key IS NOT NULL",
        )
        .bind(campaign)
        .fetch_all(&mut *tx)
        .await?;
        let mut imported: BTreeSet<(String, Date)> = BTreeSet::new();
        for r in &imported_days {
            imported.insert((r.try_get("platform")?, r.try_get("spent_on")?));
        }
        let manual = sqlx::query(
            "SELECT id, spent_on, amount_minor, currency, channel FROM campaigns.spend_entry \
             WHERE campaign_id = $1 AND source = 'manual' ORDER BY spent_on, id",
        )
        .bind(campaign)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await.map_err(Failure::from)?;

        let platforms: Vec<String> = drafts.keys().cloned().collect();
        let mut overlaps = Vec::new();
        for r in &manual {
            let channel: String = r.try_get("channel")?;
            let date: Date = r.try_get("spent_on")?;
            let named = channel.trim().to_lowercase();
            let Some(platform) = platforms
                .iter()
                .find(|p| named == **p || named == channel_of(p).to_lowercase())
            else {
                continue;
            };
            if imported.contains(&(platform.clone(), date)) {
                overlaps.push(ImportOverlap {
                    entry_id: r.try_get::<Uuid, _>("id")?,
                    date,
                    amount: Money {
                        amount_minor: r.try_get("amount_minor")?,
                        currency: r.try_get("currency")?,
                    },
                    channel,
                    platform: platform.clone(),
                });
            }
        }

        let sources = drafts
            .into_iter()
            .map(|(platform, d)| ImportSource {
                platform,
                spend: Money {
                    amount_minor: d.spend,
                    currency: company.clone(),
                },
                impressions: d.impressions,
                clicks: d.clicks,
                first_day: d.first_day,
                // Complete through the earliest account's coverage; none yet for an account
                // without a completed run.
                imported_through: if d.covered.iter().any(Option::is_none) {
                    None
                } else {
                    d.covered.iter().flatten().min().copied()
                },
                stale_since: d.stale,
                objects: d.objects,
                status: if d.status.is_empty() {
                    "active".to_owned()
                } else {
                    d.status.to_owned()
                },
                pending_restatements: d.pending,
            })
            .collect();
        Ok(CampaignImport {
            sources,
            reach,
            overlaps,
        })
    }

    /// The ad connectors of the integrations catalog, through the late port. People only.
    pub(crate) async fn import_connectors_in(&self, cx: &Ctx) -> Result<AdConnectorList, Failure> {
        self.import_access(cx, Action::Read)?;
        let list = self
            .deps
            .ad_connectors
            .get()
            .ad_connectors(cx)
            .await
            .map_err(|e| {
                tracing::warn!(error = %e, "campaigns: the ad connector list is unavailable");
                CampaignsError::Unavailable
            })?;
        Ok(AdConnectorList {
            items: list
                .into_iter()
                .map(|c| AdConnectorInfo {
                    provider: c.provider,
                    name: c.name,
                    platform: c.platform,
                    installed: c.installed,
                    connected: c.connected,
                })
                .collect(),
        })
    }
}
