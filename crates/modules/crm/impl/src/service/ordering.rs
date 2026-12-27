//! Order within a stage column and the moves between stages (CC4 D4, modelled on Tasks D5):
//! a transaction-scoped advisory lock per column (`crm.rank:<stage id>`) taken before any row
//! lock, ranks computed from the anchors' current neighbours under that lock, and a retry when a
//! row changed column between the unlocked read and the locked one.

use std::collections::BTreeMap;

use uuid::Uuid;
use wrapt_core::{Ctx, Version};
use wrapt_crm_api::{
    CloseDeal, CloseOutcome, CrmError, DEAL, Deal, DealClosedV1, DealReopenedV1,
    DealStageChangedV1, DealStatus, DealUpdatedV1, FieldChange, MoveDeal, NextActionsOnClose,
    ReopenDeal, StageKind,
};
use wrapt_db::Tx;
use wrapt_graph::EntityMetaPatch;

use super::{
    Failure, Service, acl_snapshot, deals, diff, in_tx, invalid, next_version, provenance,
    unavailable, view,
};
use crate::repo::{self, DealRow, Which};

/// A stage as the order code needs it.
#[derive(Debug, Clone)]
pub(crate) struct StageInfo {
    pub(crate) id: Uuid,
    pub(crate) key: String,
    pub(crate) name: String,
    pub(crate) kind: StageKind,
    pub(crate) win_probability_pct: i32,
}

fn stage_of(r: &sqlx::postgres::PgRow) -> Result<StageInfo, Failure> {
    use sqlx::Row;
    Ok(StageInfo {
        id: r.try_get("id")?,
        key: r.try_get("key")?,
        name: r.try_get("name")?,
        kind: deals::parse_kind(&r.try_get::<String, _>("kind")?)?,
        win_probability_pct: r.try_get("win_probability_pct")?,
    })
}

pub(crate) async fn stage_by_key(
    tx: &mut Tx,
    pipeline: Uuid,
    key: &str,
) -> Result<Option<StageInfo>, Failure> {
    sqlx::query("SELECT id, key, name, kind, win_probability_pct FROM crm.stage WHERE pipeline_id = $1 AND key = $2")
        .bind(pipeline)
        .bind(key)
        .fetch_optional(&mut **tx)
        .await?
        .map(|r| stage_of(&r))
        .transpose()
}

pub(crate) async fn first_open_stage(tx: &mut Tx, pipeline: Uuid) -> Result<StageInfo, Failure> {
    let row = sqlx::query(
        "SELECT id, key, name, kind, win_probability_pct FROM crm.stage WHERE pipeline_id = $1 AND kind = 'open' \
         ORDER BY position LIMIT 1",
    )
    .bind(pipeline)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or_else(|| invalid("/stage", "The pipeline has no open stage."))?;
    stage_of(&row)
}

async fn stage_of_kind(tx: &mut Tx, pipeline: Uuid, kind: StageKind) -> Result<StageInfo, Failure> {
    let row = sqlx::query(
        "SELECT id, key, name, kind, win_probability_pct FROM crm.stage WHERE pipeline_id = $1 AND kind = $2 \
         ORDER BY position LIMIT 1",
    )
    .bind(pipeline)
    .bind(kind.as_str())
    .fetch_optional(&mut **tx)
    .await?
    .ok_or_else(|| unavailable("stage kind"))?;
    stage_of(&row)
}

/// Every rank writer takes the column lock before any row lock.
pub(crate) async fn column_lock(tx: &mut Tx, stage: Uuid) -> Result<(), Failure> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!("crm.rank:{stage}"))
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// The rank that puts a deal on top of an open column.
pub(crate) async fn top_rank(tx: &mut Tx, stage: Uuid, excluding: Uuid) -> Result<String, Failure> {
    let first: Option<String> = sqlx::query_scalar(
        "SELECT rank FROM crm.deal WHERE stage_id = $1 AND status = 'open' AND deleted_at IS NULL \
         AND id <> $2 ORDER BY rank LIMIT 1",
    )
    .bind(stage)
    .bind(excluding)
    .fetch_optional(&mut **tx)
    .await?;
    wrapt_core::rank::between(None, first.as_deref())
        .map_err(|_| CrmError::Conflict { existing: None }.into())
}

fn bad_anchor(pointer: &str) -> CrmError {
    invalid(
        pointer,
        "The anchor must be another readable, open deal in the target column.",
    )
}

impl Service {
    pub(crate) async fn move_deal_in(
        &self,
        cx: &Ctx,
        key: &str,
        input: MoveDeal,
        expected: Option<Version>,
    ) -> Result<Deal, Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(DEAL, key).ok_or(CrmError::NotFound)?;
        let (s, caller) = (self.clone(), cx.clone());
        let hint = self.deal_hint(cx, which).await;
        super::project::hinted(
            hint,
            Box::pin(in_tx(&self.deps.db, cx, move |tx| {
                let (s, cx, input) = (s.clone(), caller.clone(), input.clone());
                Box::pin(async move {
                    let deal = s.move_tx(tx, &cx, which, input, expected).await?;
                    super::replay::enlisted(tx, &cx, &deal).await?;
                    Ok(deal)
                })
            })),
        )
        .await
    }

    async fn move_tx(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: Which,
        input: MoveDeal,
        expected: Option<Version>,
    ) -> Result<Deal, Failure> {
        let observed = repo::read_deal(tx, cx.principal(), which, false, false).await?;
        let target = match input.stage.as_deref() {
            Some(key) => stage_by_key(tx, observed.pipeline_id, key)
                .await?
                .ok_or_else(|| invalid("/stage", "The stage does not exist in the pipeline."))?,
            None => StageInfo {
                id: observed.stage_id,
                key: observed.stage_key.clone(),
                name: observed.stage_name.clone(),
                kind: deals::parse_kind(&observed.stage_kind)?,
                win_probability_pct: observed.win_probability_pct,
            },
        };
        if target.kind != StageKind::Open {
            return Err(invalid("/stage", "Won and Lost are reached through :close.").into());
        }
        column_lock(tx, target.id).await?;
        let mut anchors = Vec::new();
        for (pointer, key) in [
            ("/after", input.after.as_deref()),
            ("/before", input.before.as_deref()),
        ] {
            if let Some(key) = key {
                let which = repo::parse_key(DEAL, key).ok_or_else(|| bad_anchor(pointer))?;
                let anchor = repo::read_deal(tx, cx.principal(), which, false, false)
                    .await
                    .map_err(|e| match e {
                        Failure::Error(CrmError::NotFound) => Failure::Error(bad_anchor(pointer)),
                        other => other,
                    })?;
                if anchor.id == observed.id {
                    return Err(bad_anchor(pointer).into());
                }
                anchors.push((pointer, anchor.id));
            }
        }
        // Row locks in ascending id order, after the column lock.
        let mut ids: Vec<Uuid> = std::iter::once(observed.id)
            .chain(anchors.iter().map(|a| a.1))
            .collect();
        ids.sort_unstable();
        ids.dedup();
        let mut locked = Vec::with_capacity(ids.len());
        for id in ids {
            locked.push(
                repo::read_deal(tx, cx.principal(), Which::Id(id), false, true)
                    .await
                    .map_err(|e| match e {
                        Failure::Error(CrmError::NotFound) => Failure::Restart,
                        other => other,
                    })?,
            );
        }
        let old = locked
            .iter()
            .find(|d| d.id == observed.id)
            .ok_or(CrmError::NotFound)?
            .clone();
        if old.stage_id != observed.stage_id || old.status != observed.status {
            return Err(Failure::Restart);
        }
        self.require_write(cx, &old.guard()).await?;
        self.agent_write(cx, expected)?;
        if old.status != "open" {
            return Err(invalid(
                "/status",
                "Only open deals move; reopen a closed deal first.",
            )
            .into());
        }
        if expected.is_some() {
            let current = view::deal(tx, &self.currencies(), cx.principal(), &old).await?;
            Service::stale(expected, old.version, old.id, &current)?;
        }
        let rank_of = |pointer: &str| -> Result<Option<String>, CrmError> {
            let Some((_, id)) = anchors.iter().find(|a| a.0 == pointer) else {
                return Ok(None);
            };
            let anchor = locked
                .iter()
                .find(|d| d.id == *id)
                .ok_or_else(|| bad_anchor(pointer))?;
            if anchor.stage_id != target.id || anchor.status != "open" {
                return Err(bad_anchor(pointer));
            }
            Ok(Some(anchor.rank.clone()))
        };
        let after = rank_of("/after")?;
        let before = rank_of("/before")?;
        let rank = if let Some(after) = after {
            let next: Option<String> = sqlx::query_scalar(
                "SELECT rank FROM crm.deal WHERE stage_id = $1 AND status = 'open' AND deleted_at IS NULL \
                 AND id <> $2 AND rank > $3 ORDER BY rank LIMIT 1",
            )
            .bind(target.id)
            .bind(old.id)
            .bind(&after)
            .fetch_optional(&mut **tx)
            .await?;
            wrapt_core::rank::between(Some(&after), next.as_deref()).map_err(unavailable)?
        } else if let Some(before) = before {
            let previous: Option<String> = sqlx::query_scalar(
                "SELECT rank FROM crm.deal WHERE stage_id = $1 AND status = 'open' AND deleted_at IS NULL \
                 AND id <> $2 AND rank < $3 ORDER BY rank DESC LIMIT 1",
            )
            .bind(target.id)
            .bind(old.id)
            .bind(&before)
            .fetch_optional(&mut **tx)
            .await?;
            wrapt_core::rank::between(previous.as_deref(), Some(&before)).map_err(unavailable)?
        } else {
            top_rank(tx, target.id, old.id).await?
        };
        let mut r = old.clone();
        r.rank = rank;
        let stage_changed = target.id != old.stage_id;
        if stage_changed {
            r.stage_id = target.id;
            r.stage_key.clone_from(&target.key);
            r.stage_name.clone_from(&target.name);
            r.stage_entered_at = cx.now();
        }
        let mut changes = BTreeMap::new();
        // The rank always changes the representation, a reorder inside one column included.
        changes.insert(
            "rank".to_owned(),
            FieldChange {
                from: serde_json::json!(old.rank),
                to: serde_json::json!(r.rank),
            },
        );
        diff(&mut changes, "stage", &old.stage_key, &r.stage_key)?;
        self.save_changed(tx, cx, &old, r, changes, stage_changed.then_some(()), None)
            .await
    }

    pub(crate) async fn close_deal_in(
        &self,
        cx: &Ctx,
        key: &str,
        input: CloseDeal,
        expected: Option<Version>,
    ) -> Result<Deal, Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(DEAL, key).ok_or(CrmError::NotFound)?;
        let reason = Self::close_reason(&input)?;
        let (s, caller) = (self.clone(), cx.clone());
        let hint = self.deal_hint(cx, which).await;
        super::project::hinted(
            hint,
            Box::pin(in_tx(&self.deps.db, cx, move |tx| {
                let (s, cx, input, reason) =
                    (s.clone(), caller.clone(), input.clone(), reason.clone());
                Box::pin(async move {
                    let deal = s
                        .close_deal_tx(tx, &cx, which, &input, reason, expected)
                        .await?;
                    super::replay::enlisted(tx, &cx, &deal).await?;
                    Ok(deal)
                })
            })),
        )
        .await
    }

    /// Checks a close request before any row is touched; returns the cleaned lost reason.
    pub(crate) fn close_reason(input: &CloseDeal) -> Result<Option<String>, Failure> {
        let reason = match (input.outcome, input.reason.as_deref().map(str::trim)) {
            (_, None | Some("")) => None,
            (CloseOutcome::Lost, Some(r)) if r.chars().count() <= 200 => Some(r.to_owned()),
            (CloseOutcome::Lost, Some(_)) => {
                return Err(
                    invalid("/reason", "The reason must be at most 200 characters.").into(),
                );
            }
            (CloseOutcome::Won, Some(_)) => {
                return Err(invalid("/reason", "Only a lost deal has a reason.").into());
            }
        };
        Ok(reason)
    }

    /// Closes a deal in the caller's transaction.
    pub(crate) async fn close_deal_tx(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: Which,
        input: &CloseDeal,
        reason: Option<String>,
        expected: Option<Version>,
    ) -> Result<Deal, Failure> {
        let old = repo::read_deal(tx, cx.principal(), which, false, true).await?;
        self.require_write(cx, &old.guard()).await?;
        self.agent_write(cx, expected)?;
        if expected.is_some() {
            let current = view::deal(tx, &self.currencies(), cx.principal(), &old).await?;
            Service::stale(expected, old.version, old.id, &current)?;
        }
        let outcome = input.outcome;
        let status = DealStatus::parse(outcome.as_str()).ok_or_else(|| unavailable("status"))?;
        let previous = DealStatus::parse(&old.status).ok_or_else(|| unavailable("status"))?;
        if previous == status && old.lost_reason == reason {
            return view::deal(tx, &self.currencies(), cx.principal(), &old).await;
        }
        let kind = if outcome == CloseOutcome::Won {
            StageKind::Won
        } else {
            StageKind::Lost
        };
        let target = stage_of_kind(tx, old.pipeline_id, kind).await?;
        let mut r = old.clone();
        r.status = status.as_str().into();
        r.lost_reason = reason;
        let stage_changed = target.id != old.stage_id;
        if stage_changed {
            r.stage_id = target.id;
            r.stage_key.clone_from(&target.key);
            r.stage_name.clone_from(&target.name);
            r.stage_kind = target.kind.as_str().into();
            r.win_probability_pct = target.win_probability_pct;
            r.stage_entered_at = cx.now();
        }
        // A change of outcome sets `closed_at` again; closed cards order by it.
        if previous != status || old.closed_at.is_none() {
            r.closed_at = Some(cx.now());
        }
        let mut changes = BTreeMap::new();
        diff(&mut changes, "status", &old.status, &r.status)?;
        diff(&mut changes, "stage", &old.stage_key, &r.stage_key)?;
        let closed = self
            .save_changed(
                tx,
                cx,
                &old,
                r,
                changes,
                stage_changed.then_some(()),
                Some(Transition::Closed { outcome, previous }),
            )
            .await?;
        // Durable completion: one job per open next-action task, committed
        // with the close; the shown next action goes with the closed deal.
        if input.next_actions == NextActionsOnClose::Complete {
            self.enqueue_completions(tx, old.id, "deal_closed").await?;
        }
        if self.recompute_mirror(tx, cx, old.id).await? {
            let fresh =
                repo::read_deal(tx, cx.principal(), Which::Id(old.id), false, false).await?;
            return view::deal(tx, &self.currencies(), cx.principal(), &fresh).await;
        }
        Ok(closed)
    }

    pub(crate) async fn reopen_deal_in(
        &self,
        cx: &Ctx,
        key: &str,
        input: ReopenDeal,
        expected: Option<Version>,
    ) -> Result<Deal, Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(DEAL, key).ok_or(CrmError::NotFound)?;
        let (s, caller) = (self.clone(), cx.clone());
        in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, input) = (s.clone(), caller.clone(), input.clone());
            Box::pin(async move {
                let deal = s.reopen_deal_tx(tx, &cx, which, &input, expected).await?;
                super::replay::enlisted(tx, &cx, &deal).await?;
                Ok(deal)
            })
        })
        .await
    }

    /// Reopens a closed deal in the caller's transaction.
    pub(crate) async fn reopen_deal_tx(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: Which,
        input: &ReopenDeal,
        expected: Option<Version>,
    ) -> Result<Deal, Failure> {
        let observed = repo::read_deal(tx, cx.principal(), which, false, false).await?;
        let target = stage_by_key(tx, observed.pipeline_id, &input.stage)
            .await?
            .ok_or_else(|| invalid("/stage", "The stage does not exist in the pipeline."))?;
        if target.kind != StageKind::Open {
            return Err(invalid("/stage", "A deal is reopened into an open stage.").into());
        }
        column_lock(tx, target.id).await?;
        let old = repo::read_deal(tx, cx.principal(), which, false, true).await?;
        if old.status != observed.status {
            return Err(Failure::Restart);
        }
        self.require_write(cx, &old.guard()).await?;
        self.agent_write(cx, expected)?;
        let from_outcome = match old.status.as_str() {
            "won" => CloseOutcome::Won,
            "lost" => CloseOutcome::Lost,
            _ => {
                return Err(invalid("/status", "Only a won or lost deal can be reopened.").into());
            }
        };
        if expected.is_some() {
            let current = view::deal(tx, &self.currencies(), cx.principal(), &old).await?;
            Service::stale(expected, old.version, old.id, &current)?;
        }
        if let Some(existing) =
            deals::open_deal_key(tx, cx, old.company_id, Some(old.pipeline_id), Some(old.id))
                .await?
        {
            return Err(CrmError::Conflict {
                existing: Some(existing),
            }
            .into());
        }
        let mut r = old.clone();
        r.status = DealStatus::Open.as_str().into();
        r.closed_at = None;
        r.lost_reason = None;
        r.stage_id = target.id;
        r.stage_key.clone_from(&target.key);
        r.stage_name.clone_from(&target.name);
        r.stage_kind = target.kind.as_str().into();
        r.win_probability_pct = target.win_probability_pct;
        r.stage_entered_at = cx.now();
        r.rank = top_rank(tx, target.id, old.id).await?;
        // A reopened deal takes the value of the rule as it is now (a closed deal kept the value it
        // closed with); an overridden one keeps its own.
        if let Some(recomputed) = self.recomputed(tx, &r).await? {
            r.value_cents = recomputed.value_cents;
            r.value_one_time_cents = recomputed.value_one_time_cents;
        }
        let mut changes = BTreeMap::new();
        diff(&mut changes, "status", &old.status, &r.status)?;
        diff(&mut changes, "stage", &old.stage_key, &r.stage_key)?;
        diff(&mut changes, "rank", &old.rank, &r.rank)?;
        diff(
            &mut changes,
            "value_cents",
            &old.value_cents,
            &r.value_cents,
        )?;
        diff(
            &mut changes,
            "value_one_time_cents",
            &old.value_one_time_cents,
            &r.value_one_time_cents,
        )?;
        let reopened = self
            .save_changed(
                tx,
                cx,
                &old,
                r,
                changes,
                Some(()),
                Some(Transition::Reopened { from_outcome }),
            )
            .await?;
        // The reopened deal shows its open next action again.
        if self.recompute_mirror(tx, cx, old.id).await? {
            let fresh =
                repo::read_deal(tx, cx.principal(), Which::Id(old.id), false, false).await?;
            return view::deal(tx, &self.currencies(), cx.principal(), &fresh).await;
        }
        Ok(reopened)
    }

    /// Saves a changed, locked deal and emits its events: `updated` always, `stage_changed` when
    /// the stage changed, and the transition's own event.
    #[allow(clippy::too_many_arguments)]
    async fn save_changed(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        old: &DealRow,
        mut r: DealRow,
        changes: BTreeMap<String, FieldChange>,
        stage_changed: Option<()>,
        transition: Option<Transition>,
    ) -> Result<Deal, Failure> {
        r.version = next_version(old.version)?;
        r.updated_at = cx.now();
        r.updated_by = cx.actor().user_id().as_uuid();
        r.updated_via = serde_json::to_value(cx.actor()).map_err(unavailable)?;
        repo::save_deal(tx, &r).await?;
        if stage_changed.is_some() {
            repo::record_stage_entry(tx, r.id, r.stage_id, r.stage_entered_at).await?;
        }
        if stage_changed.is_some() {
            self.deps
                .graph
                .update_entity(
                    tx,
                    r.id,
                    EntityMetaPatch {
                        title: None,
                        chip_state: Some(Some(r.stage_key.clone())),
                        acl: None,
                    },
                )
                .await?;
        }
        // A value the rule derived is not a human value (CRM-FR-33).
        let tracked: Vec<&str> = changes
            .keys()
            .map(String::as_str)
            .filter(|k: &&str| *k != "value_cents")
            .collect();
        provenance::record(tx, cx, r.id, tracked, &self.source(cx)).await?;
        let fresh = repo::read_deal(tx, cx.principal(), Which::Id(r.id), false, false).await?;
        let acl = acl_snapshot(&fresh.guard())?;
        // The facets describe the deal after the change.
        let facets = deals::facets(&fresh);
        self.emit(
            tx,
            "crm.deal.updated",
            &fresh.key(),
            fresh.id,
            fresh.version,
            &DealUpdatedV1 {
                company_id: fresh.company_id,
                changes,
            },
            acl.clone(),
            facets.clone(),
        )
        .await?;
        if stage_changed.is_some() {
            self.emit(
                tx,
                "crm.deal.stage_changed",
                &fresh.key(),
                fresh.id,
                fresh.version,
                &DealStageChangedV1 {
                    from_stage: old.stage_key.clone(),
                    to_stage: fresh.stage_key.clone(),
                    from_kind: deals::parse_kind(&old.stage_kind)?,
                    to_kind: deals::parse_kind(&fresh.stage_kind)?,
                },
                acl.clone(),
                facets.clone(),
            )
            .await?;
        }
        match transition {
            Some(Transition::Closed { outcome, previous }) => {
                self.emit(
                    tx,
                    "crm.deal.closed",
                    &fresh.key(),
                    fresh.id,
                    fresh.version,
                    &DealClosedV1 {
                        outcome,
                        reason: fresh.lost_reason.clone(),
                        previous_status: previous,
                    },
                    acl,
                    facets,
                )
                .await?;
            }
            Some(Transition::Reopened { from_outcome }) => {
                self.emit(
                    tx,
                    "crm.deal.reopened",
                    &fresh.key(),
                    fresh.id,
                    fresh.version,
                    &DealReopenedV1 {
                        stage: fresh.stage_key.clone(),
                        from_outcome,
                    },
                    acl,
                    facets,
                )
                .await?;
            }
            None => {}
        }
        view::deal(tx, &self.currencies(), cx.principal(), &fresh).await
    }
}

enum Transition {
    Closed {
        outcome: CloseOutcome,
        previous: DealStatus,
    },
    Reopened {
        from_outcome: CloseOutcome,
    },
}
