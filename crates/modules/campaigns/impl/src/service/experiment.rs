//! The holdout and the A/B link of a campaign (CM7a plan 2.5, decision D4 and review B2, M8).
//! One of the two at most; the A/B module is read as the caller through a port, and the lift
//! comes only from the linked test's results.

use serde_json::{Value, json};
use std::collections::BTreeMap;
use wrapt_authz::Action;
use wrapt_campaigns_api::{
    CampaignExperiment, CampaignExperimentRef, CampaignHoldout, CampaignSetExperiment,
    CampaignUpdatedV1, CampaignsError, FieldChange,
};
use wrapt_core::{Ctx, Version};

use super::write::{agent_direct, check_version};
use super::{Failure, Service, in_tx, invalid, is_agent, next_version, require_row, unavailable};
use crate::events::facets;
use crate::lift::lift_of;
use crate::repo::{self, ExperimentRow};

const MAX_AUDIENCE: usize = 500;
const MAX_NOTE: usize = 2000;

/// `AB-n` with a positive number.
fn ab_key_ok(key: &str) -> bool {
    key.strip_prefix("AB-")
        .is_some_and(|n| !n.is_empty() && n.len() <= 18 && n.bytes().all(|b| b.is_ascii_digit()))
}

/// A holdout checked and trimmed.
fn clean_holdout(h: &CampaignHoldout) -> Result<CampaignHoldout, CampaignsError> {
    let audience = h.audience.trim();
    if audience.is_empty() || audience.chars().count() > MAX_AUDIENCE {
        return Err(invalid(
            "/holdout/audience",
            "Describe who is held out in 1 to 500 characters, without personal data.",
        ));
    }
    if !(1..=50).contains(&h.size_pct) {
        return Err(invalid(
            "/holdout/size_pct",
            "The share is 1 to 50 percent.",
        ));
    }
    if !(1..=365).contains(&h.duration_days) {
        return Err(invalid(
            "/holdout/duration_days",
            "The duration is 1 to 365 days.",
        ));
    }
    let note = match h.note.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
        Some(n) if n.chars().count() > MAX_NOTE => {
            return Err(invalid("/holdout/note", "At most 2000 characters."));
        }
        Some(n) => Some(n.to_owned()),
        None => None,
    };
    Ok(CampaignHoldout {
        audience: audience.to_owned(),
        size_pct: h.size_pct,
        duration_days: h.duration_days,
        note,
    })
}

fn holdout_of(v: &Option<Value>) -> Option<CampaignHoldout> {
    v.as_ref()
        .and_then(|v| serde_json::from_value(v.clone()).ok())
}

/// What the event says about the link: never the holdout's text.
fn summary(e: &ExperimentRow) -> Value {
    json!({"ab_key": e.ab_key, "holdout": e.holdout.is_some()})
}

impl Service {
    /// The link or holdout of the campaign with the lift of the linked test.
    pub(crate) async fn experiment_in(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<CampaignExperiment, Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        let mut tx = self.begin_read(cx).await?;
        let row = repo::read_campaign(&mut tx, cx.principal(), which, false).await?;
        require_row(cx, Action::Read, &row.guard())?;
        let stored = repo::experiment_of(&mut tx, row.id).await?;
        tx.rollback().await.map_err(Failure::from)?;
        self.experiment_view(cx, &stored).await
    }

    async fn experiment_view(
        &self,
        cx: &Ctx,
        stored: &ExperimentRow,
    ) -> Result<CampaignExperiment, Failure> {
        let mut out = CampaignExperiment {
            ab: None,
            holdout: holdout_of(&stored.holdout),
            lift: None,
            lift_unavailable: None,
        };
        let Some(ab_key) = &stored.ab_key else {
            return Ok(out);
        };
        // While A/B is not enabled the link reads as absent, with its lift.
        let Some(experiments) = self.deps.experiments.get() else {
            return Ok(out);
        };
        // A test the caller cannot read is hidden, with its lift.
        let Some(info) = experiments.get(cx, ab_key).await.map_err(unavailable)? else {
            return Ok(out);
        };
        out.ab = Some(CampaignExperimentRef {
            key: info.key,
            title: info.title,
            status: info.status,
            url: info.url,
        });
        match experiments.results(cx, ab_key).await.map_err(unavailable)? {
            Some(results) => match lift_of(&results) {
                Ok(lift) => out.lift = Some(lift),
                Err(why) => out.lift_unavailable = Some(why),
            },
            None => {
                out.lift_unavailable =
                    Some(wrapt_campaigns_api::CampaignLiftUnavailable::NoResults);
            }
        }
        Ok(out)
    }

    pub(crate) async fn set_experiment_in(
        &self,
        cx: &Ctx,
        key: &str,
        input: CampaignSetExperiment,
        expected: Option<Version>,
    ) -> Result<(CampaignExperiment, Version), Failure> {
        self.enabled(cx)?;
        repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        if input.ab_key.is_some() && input.holdout.is_some() {
            return Err(
                invalid("/", "A campaign has a linked test or a holdout, not both.").into(),
            );
        }
        let holdout = input.holdout.as_ref().map(clean_holdout).transpose()?;
        let ab_key = input.ab_key.as_deref().map(str::trim).map(str::to_owned);
        if let Some(k) = &ab_key
            && !ab_key_ok(k)
        {
            return Err(invalid("/ab_key", "A test key looks like AB-12.").into());
        }
        if is_agent(cx) {
            if expected.is_none() {
                return Err(CampaignsError::PreconditionRequired.into());
            }
            agent_direct(cx)?;
        }
        if let Some(k) = &ab_key {
            // Nothing is written while A/B is off: the link is refused with a typed reason.
            let Some(experiments) = self.deps.experiments.get() else {
                tracing::info!("a test link was refused: the A/B Tests module is not enabled");
                return Err(CampaignsError::AbUnavailable.into());
            };
            if experiments.get(cx, k).await.map_err(unavailable)?.is_none() {
                return Err(CampaignsError::UnknownExperiment.into());
            }
        }
        let next = ExperimentRow {
            ab_key,
            holdout: holdout
                .as_ref()
                .map(serde_json::to_value)
                .transpose()
                .map_err(unavailable)?,
        };
        let (s, caller, key) = (self.clone(), cx.clone(), key.to_owned());
        let (stored, version) = in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, key, next) = (s.clone(), caller.clone(), key.clone(), next.clone());
            Box::pin(async move {
                let (old, _) = s.writable(tx, &cx, &key).await?;
                check_version(expected, old.version)?;
                let before = repo::experiment_of(tx, old.id).await?;
                if before == next {
                    return Ok((next, old.version));
                }
                let mut r = old.clone();
                r.version = next_version(old.version)?;
                r.updated_at = cx.now();
                r.updated_by = cx.actor().user_id().as_uuid();
                r.updated_via = serde_json::to_value(cx.actor()).map_err(unavailable)?;
                repo::save_campaign(tx, &r).await?;
                repo::save_experiment(tx, r.id, &next).await?;
                let mut changes = BTreeMap::new();
                changes.insert(
                    "experiment".to_owned(),
                    FieldChange {
                        from: summary(&before),
                        to: summary(&next),
                    },
                );
                s.emit(
                    tx,
                    "campaigns.campaign.updated",
                    &r,
                    &CampaignUpdatedV1 {
                        changes,
                        ..CampaignUpdatedV1::default()
                    },
                    facets(&r.status, &r.kind),
                )
                .await?;
                s.record_effect(
                    tx,
                    &cx,
                    || json!({"key": key, "experiment": summary(&next)}),
                )
                .await?;
                Ok((next, r.version))
            })
        })
        .await?;
        Ok((self.experiment_view(cx, &stored).await?, version))
    }
}
