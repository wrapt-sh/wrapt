//! Deals (CC4 D4): create beside a company, read, merge-patch, and the value rule. Moving between
//! stages, closing and reopening are in `ordering`.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};
use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_core::{Ctx, Version, id::UserId};
use wrapt_crm_api::{
    COMPANY, CreateDeal, CrmError, DEAL, Deal, DealCreatedV1, DealOwnerChangedV1, DealPatch,
    DealStageChangedV1, DealStatus, DealUpdatedV1, FieldChange, FieldEntity, StageKind,
};
use wrapt_db::{DbError, Tx};
use wrapt_graph::{Acl, EntityMetaPatch, NewEntity};

use super::{
    Failure, Service, acl_snapshot, agent_create, custom, diff, in_tx, invalid, next_version,
    ordering, pricing, provenance, require_row, unavailable, view,
};
use crate::repo::{self, DealRow, Which};

/// The facets every deal event carries.
pub(crate) fn facets(d: &DealRow) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("company_ref".into(), json!(d.company_key()));
    m.insert("company_status".into(), json!(d.company_status));
    m.insert("pipeline".into(), json!(d.pipeline_slug));
    m.insert("stage".into(), json!(d.stage_key));
    m.insert("stage_kind".into(), json!(d.stage_kind));
    m.insert("status".into(), json!(d.status));
    m.insert("owner_id".into(), json!(d.owner_id));
    m
}

/// The amounts and flag of a deal, as an undone proposal restores them.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ValueRestore {
    pub monthly: Option<i64>,
    pub one_time: Option<i64>,
    pub manual: bool,
}

impl Service {
    pub(crate) async fn get_deal(&self, cx: &Ctx, key: &str) -> Result<Deal, Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(DEAL, key).ok_or(CrmError::NotFound)?;
        let hint = self.deal_hint(cx, which).await;
        let mut tx = self.begin(cx).await?;
        let mut row = repo::read_deal_any(&mut tx, cx.principal(), which, false, false).await?;
        require_row(cx, Action::Read, &row.guard())?;
        // A merged key answers with the surviving deal and the key asked for (CC6 D9).
        let asked = (row.status == "merged").then(|| row.key());
        if asked.is_some() {
            let survivor = repo::merged_into(&mut tx, "deal", row.id)
                .await?
                .ok_or(CrmError::NotFound)?;
            row = repo::read_deal(
                &mut tx,
                cx.principal(),
                repo::Which::Id(survivor),
                false,
                false,
            )
            .await?;
            require_row(cx, Action::Read, &row.guard())?;
        }
        let mut deal = super::project::hinted(
            hint,
            view::deal(&mut tx, &self.currencies(), cx.principal(), &row),
        )
        .await?;
        deal.redirected_from = asked;
        Ok(deal)
    }

    pub(crate) async fn create_deal_in(
        &self,
        cx: &Ctx,
        input: CreateDeal,
    ) -> Result<Deal, Failure> {
        self.module_access(cx, Action::Write)?;
        agent_create(cx)?;
        let company = repo::parse_key(COMPANY, &input.company).ok_or_else(|| {
            invalid(
                "/company",
                "The company must be an existing company key such as C-1.",
            )
        })?;
        self.check_owner(input.owner_id.as_ref().map(UserId::as_uuid), "/owner_id")
            .await?;
        let source = input
            .source
            .as_deref()
            .map(|s| super::companies::clean_text("/source", s))
            .transpose()?;
        // The company's key names the project (PJ6 B2); a `project` that is also given must be it.
        let named = self.for_create(input.project.as_deref());
        let named = if named.selector.is_some() {
            Some(named.project(cx, true).await?)
        } else {
            None
        };
        let (s, caller) = (self.clone(), cx.clone());
        let outcome = in_tx(&self.deps.db, cx, {
            let input = input.clone();
            move |tx| {
                let (s, cx, input, source) =
                    (s.clone(), caller.clone(), input.clone(), source.clone());
                Box::pin(async move {
                    let company = repo::read_company(tx, cx.principal(), company, false, false)
                        .await
                        .map_err(|e| match e {
                            Failure::Error(CrmError::NotFound) => Failure::Error(invalid(
                                "/company",
                                "The company must be an existing company key such as C-1.",
                            )),
                            other => other,
                        })?;
                    require_row(&cx, Action::Write, &company.guard())?;
                    s.writable(&cx, company.project_id).await?;
                    if let Some(named) = named
                        && repo::project_of(company.project_id) != named
                    {
                        return Err(
                            invalid("/project", "The company is in another project.").into()
                        );
                    }
                    let deal = s
                        .create_deal_for(
                            tx,
                            &cx,
                            &company,
                            input.pipeline.as_deref(),
                            input.stage.as_deref(),
                            input.owner_id.as_ref().map(UserId::as_uuid),
                            source,
                            input.custom.clone(),
                        )
                        .await?;
                    view::deal(tx, &s.currencies(), cx.principal(), &deal).await
                })
            }
        })
        .await;
        match outcome {
            Err(Failure::Db(DbError::Conflict {
                constraint: Some(ref name),
                ..
            })) if name == "one_open_deal" => {
                let mut tx = self.begin(cx).await?;
                let which = repo::parse_key(COMPANY, &input.company).ok_or(CrmError::NotFound)?;
                let company =
                    repo::read_company(&mut tx, cx.principal(), which, false, false).await?;
                let existing = open_deal_key(&mut tx, cx, company.id, None, None).await?;
                Err(CrmError::Conflict { existing }.into())
            }
            other => other,
        }
    }

    /// Creates a deal for a company on the top of an open column. Runs in the caller's
    /// transaction; the company row is already read.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn create_deal_for(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        company: &repo::CompanyRow,
        pipeline: Option<&str>,
        stage: Option<&str>,
        owner: Option<Uuid>,
        source: Option<String>,
        values: Map<String, Value>,
    ) -> Result<DealRow, Failure> {
        // A deal lives in its company's project (ADR-0112); its pipeline is looked up there.
        let project = repo::project_of(company.project_id);
        let pipeline_id = match pipeline {
            Some(slug) => super::pipelines::pipeline_id(tx, project, slug, false)
                .await
                .map_err(|e| match e {
                    Failure::Error(CrmError::NotFound) => {
                        Failure::Error(invalid("/pipeline", "The pipeline does not exist."))
                    }
                    other => other,
                })?,
            None => {
                let mut q = sqlx::QueryBuilder::new(
                    "SELECT id FROM crm.pipeline WHERE archived_at IS NULL AND ",
                );
                repo::push_in_project(&mut q, "project_id", project);
                q.push(" ORDER BY slug LIMIT 1");
                q.build_query_scalar::<Uuid>()
                    .fetch_optional(&mut **tx)
                    .await?
                    .ok_or_else(|| invalid("/pipeline", "The CRM has no pipeline."))?
            }
        };
        let target = match stage {
            Some(key) => ordering::stage_by_key(tx, pipeline_id, key)
                .await?
                .ok_or_else(|| invalid("/stage", "The stage does not exist in the pipeline."))?,
            None => ordering::first_open_stage(tx, pipeline_id).await?,
        };
        if target.kind != StageKind::Open {
            return Err(invalid("/stage", "A new deal starts in an open stage.").into());
        }
        ordering::column_lock(tx, target.id).await?;
        if let Some(existing) = open_deal_key(tx, cx, company.id, Some(pipeline_id), None).await? {
            return Err(CrmError::Conflict {
                existing: Some(existing),
            }
            .into());
        }
        let custom = custom::validate_new(tx, FieldEntity::Deal, project, &values).await?;
        let id = Uuid::now_v7();
        let actor = serde_json::to_value(cx.actor()).map_err(unavailable)?;
        let rank = ordering::top_rank(tx, target.id, id).await?;
        let value = self
            .rule_value(
                tx,
                pipeline_id,
                &company.custom,
                &Value::Object(custom.clone()),
            )
            .await?;
        let mut row = DealRow {
            id,
            number: 0,
            version: Version::INITIAL,
            visibility: "org".into(),
            acl_principals: Vec::new(),
            data_class: None,
            created_at: cx.now(),
            updated_at: cx.now(),
            created_by: cx.actor().user_id().as_uuid(),
            updated_by: cx.actor().user_id().as_uuid(),
            created_via: actor.clone(),
            updated_via: actor,
            deleted_at: None,
            company_id: company.id,
            pipeline_id,
            stage_id: target.id,
            rank,
            status: DealStatus::Open.as_str().into(),
            owner_id: owner,
            source,
            value_cents: value.as_ref().and_then(|c| c.mrr),
            value_is_manual: false,
            stage_entered_at: cx.now(),
            closed_at: None,
            lost_reason: None,
            custom: Value::Object(custom),
            stage_key: target.key.clone(),
            stage_name: target.name.clone(),
            stage_kind: target.kind.as_str().into(),
            pipeline_slug: String::new(),
            company_number: company.number,
            company_name: company.name.clone(),
            company_status: company.status.clone(),
            quantity: None,
            value_one_time_cents: value.as_ref().and_then(|c| c.one_time),
            price_id: None,
            win_probability_pct: target.win_probability_pct,
            project_id: Some(project),
        };
        let key = self
            .deps
            .graph
            .register_entity_in_project(
                tx,
                NewEntity {
                    id,
                    prefix: DEAL,
                    title: company.name.clone(),
                    chip_state: Some(target.key.clone()),
                    acl: Acl::org(),
                },
                Some(project),
            )
            .await?;
        row.number = i64::try_from(key.number()).map_err(unavailable)?;
        repo::insert_deal(tx, &row).await?;
        repo::record_stage_entry(tx, id, row.stage_id, row.stage_entered_at).await?;
        // A new deal has no next action yet: hygiene counts from here.
        sqlx::query("UPDATE crm.deal SET no_next_action_since = $2 WHERE id = $1")
            .bind(id)
            .bind(cx.now())
            .execute(&mut **tx)
            .await?;
        self.deps
            .graph
            .set_fk_link(tx, id, Some(company.id), "deal_of", "company_id")
            .await?;
        let mut keys: Vec<String> = vec!["stage".into(), "status".into()];
        for (present, key) in [
            (row.owner_id.is_some(), "owner_id"),
            (row.source.is_some(), "source"),
        ] {
            if present {
                keys.push(key.into());
            }
        }
        keys.extend(
            row.custom
                .as_object()
                .into_iter()
                .flatten()
                .map(|(k, _)| format!("custom.{k}")),
        );
        provenance::record(
            tx,
            cx,
            id,
            keys.iter().map(String::as_str),
            &self.source(cx),
        )
        .await?;
        let created = repo::read_deal(tx, cx.principal(), Which::Id(id), false, false).await?;
        let payload = DealCreatedV1 {
            number: created.number,
            company: created.company_key(),
            company_id: created.company_id,
            pipeline: created.pipeline_slug.clone(),
            stage: created.stage_key.clone(),
            stage_kind: target.kind,
            status: DealStatus::Open,
            owner_id: created.owner_id,
            source: created.source.clone(),
            value_cents: created.value_cents,
            rank: created.rank.clone(),
            stage_entered_at: created.stage_entered_at,
            custom: created
                .custom
                .as_object()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .collect(),
        };
        self.emit(
            tx,
            "crm.deal.created",
            &created.key(),
            id,
            created.version,
            &payload,
            acl_snapshot(&created.guard())?,
            facets(&created),
        )
        .await?;
        Ok(created)
    }

    pub(crate) async fn update_deal_in(
        &self,
        cx: &Ctx,
        key: &str,
        patch: DealPatch,
        expected: Option<Version>,
    ) -> Result<Deal, Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(DEAL, key).ok_or(CrmError::NotFound)?;
        let source = self.prep_deal_patch(&patch).await?;
        let (s, caller) = (self.clone(), cx.clone());
        in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, patch, source) = (s.clone(), caller.clone(), patch.clone(), source.clone());
            Box::pin(async move {
                s.update_deal_tx(tx, &cx, which, patch, source, expected)
                    .await
            })
        })
        .await
    }

    /// Checks a deal patch before any row is touched; returns the cleaned source.
    pub(crate) async fn prep_deal_patch(
        &self,
        patch: &DealPatch,
    ) -> Result<Option<Option<String>>, Failure> {
        if let Some(Some(owner)) = patch.owner_id {
            self.check_owner(Some(owner.as_uuid()), "/owner_id").await?;
        }
        if let Some(Some(v)) = patch.value_cents
            && v < 0
        {
            return Err(invalid("/value_cents", "The value cannot be negative.").into());
        }
        if let Some(Some(q)) = patch.quantity
            && !(0..=i64::from(i32::MAX)).contains(&q)
        {
            return Err(invalid("/quantity", "The quantity is 0 or more.").into());
        }
        if let Some(Some(id)) = &patch.price_id
            && !(1..=255).contains(&id.chars().count())
        {
            return Err(invalid("/price_id", "A Stripe price id has 1 to 255 characters.").into());
        }
        Ok(match &patch.source {
            Some(Some(s)) => Some(Some(super::companies::clean_text("/source", s)?)),
            Some(None) => Some(None),
            None => None,
        })
    }

    pub(crate) async fn update_deal_tx(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: Which,
        patch: DealPatch,
        source: Option<Option<String>>,
        expected: Option<Version>,
    ) -> Result<Deal, Failure> {
        self.update_deal_restoring(tx, cx, which, patch, source, expected, None)
            .await
    }

    /// `update_deal_tx`, with an optional restore of the deal's recorded amounts: an undone
    /// proposal puts back exactly what the deal held (null included), which the public
    /// `value_cents: null` (a reset to the rule, a no-op on an unpriced deal) cannot express.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn update_deal_restoring(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: Which,
        patch: DealPatch,
        source: Option<Option<String>>,
        expected: Option<Version>,
        restore: Option<ValueRestore>,
    ) -> Result<Deal, Failure> {
        // Column locks precede row locks: learn the target column before locking the row.
        let observed = repo::read_deal(tx, cx.principal(), which, false, false).await?;
        let target = match patch.stage.as_deref() {
            Some(key) => {
                let stage = ordering::stage_by_key(tx, observed.pipeline_id, key)
                    .await?
                    .ok_or_else(|| {
                        invalid("/stage", "The stage does not exist in the pipeline.")
                    })?;
                if stage.kind != StageKind::Open {
                    return Err(
                        invalid("/stage", "Won and Lost are reached through :close.").into(),
                    );
                }
                ordering::column_lock(tx, stage.id).await?;
                Some(stage)
            }
            None => None,
        };
        let old = repo::read_deal(tx, cx.principal(), which, false, true).await?;
        if old.stage_id != observed.stage_id || old.status != observed.status {
            return Err(Failure::Restart);
        }
        self.require_write(cx, &old.guard()).await?;
        self.agent_write(cx, expected)?;
        if expected.is_some() {
            let current = view::deal(tx, &self.currencies(), cx.principal(), &old).await?;
            Service::stale(expected, old.version, old.id, &current)?;
        }
        let mut r = old.clone();
        let mut changes: BTreeMap<String, FieldChange> = BTreeMap::new();
        if let Some(stage) = &target {
            if old.status != "open" {
                return Err(invalid("/stage", "Reopen a closed deal with :reopen.").into());
            }
            if stage.id != old.stage_id {
                r.stage_entered_at = cx.now();
            }
            r.stage_id = stage.id;
            r.stage_key.clone_from(&stage.key);
            r.stage_name.clone_from(&stage.name);
            r.stage_kind = stage.kind.as_str().into();
            r.win_probability_pct = stage.win_probability_pct;
            r.rank = ordering::top_rank(tx, stage.id, old.id).await?;
            diff(&mut changes, "stage", &old.stage_key, &r.stage_key)?;
            diff(&mut changes, "rank", &old.rank, &r.rank)?;
        }
        if let Some(owner) = patch.owner_id {
            r.owner_id = owner.as_ref().map(UserId::as_uuid);
        }
        if let Some(source) = source {
            r.source = source;
        }
        let mut custom_changes = BTreeMap::new();
        if let Some(values) = &patch.custom {
            let (merged, c) = custom::merge(
                tx,
                FieldEntity::Deal,
                repo::project_of(r.project_id),
                &r.custom,
                values,
            )
            .await?;
            r.custom = Value::Object(merged);
            custom_changes = c;
        }
        // Price and quantity (ADR-0111): the snapshot, the typed quantity and the value they give.
        Self::lock_money(tx, old.pipeline_id).await?;
        let rule = pricing::load_rule(tx, &self.money_currencies(), old.pipeline_id).await?;
        let current_price = pricing::load_price(tx, old.id).await?;
        let step = self
            .settle_price(
                tx,
                cx,
                &rule,
                current_price.as_ref(),
                patch.price_id.as_ref(),
            )
            .await?;
        if let Some(q) = patch.quantity {
            r.quantity = q.map(|n| i32::try_from(n).unwrap_or(i32::MAX));
        }
        let price: Option<&pricing::StoredPrice> = match &step {
            pricing::PriceStep::Keep => current_price.as_ref(),
            pricing::PriceStep::Remove => None,
            pricing::PriceStep::Set(p) => Some(p.as_ref()),
        };
        let company_custom: Value =
            sqlx::query_scalar("SELECT custom FROM crm.company WHERE id = $1")
                .bind(old.company_id)
                .fetch_one(&mut **tx)
                .await?;
        match patch.value_cents {
            Some(Some(value)) => {
                // A typed amount has the kind of the deal's price (ADR-0111).
                if pricing::typed_is_one_time(&old, price) {
                    r.value_one_time_cents = Some(value);
                    r.value_cents = None;
                } else {
                    r.value_cents = Some(value);
                    r.value_one_time_cents = None;
                }
                r.value_is_manual = true;
            }
            Some(None) => {
                match pricing::computed(&rule, &company_custom, &r.custom, r.quantity, price) {
                    Ok(Some(c)) => {
                        r.value_is_manual = false;
                        pricing::set_value(&mut r, &c);
                    }
                    // A manual pipeline: clearing the amount clears it.
                    Ok(None) if rule.manual() => {
                        r.value_is_manual = false;
                        r.value_cents = None;
                        r.value_one_time_cents = None;
                    }
                    // No price and no rule value (CP3c): nothing to go back to, so the stored
                    // amount and its flag stay (a stale tab's "reset to computed").
                    Ok(None) => {}
                    Err(e) => return Err(pricing::eval_failure(e)),
                }
            }
            None => {
                let touched =
                    patch.price_id.is_some() || patch.quantity.is_some() || patch.custom.is_some();
                if touched && r.status == "open" && !r.value_is_manual {
                    // A value that cannot be evaluated refuses the whole write.
                    if let Some(c) =
                        pricing::computed(&rule, &company_custom, &r.custom, r.quantity, price)
                            .map_err(pricing::eval_failure)?
                    {
                        pricing::set_value(&mut r, &c);
                    }
                }
            }
        }
        if let Some(rs) = &restore {
            r.value_cents = rs.monthly;
            r.value_one_time_cents = rs.one_time;
            r.value_is_manual = rs.manual;
        }
        let new_price_id = price.map(|p| p.price_id.clone());
        diff(&mut changes, "price_id", &old.price_id, &new_price_id)?;
        diff(&mut changes, "quantity", &old.quantity, &r.quantity)?;
        diff(&mut changes, "owner_id", &old.owner_id, &r.owner_id)?;
        diff(&mut changes, "source", &old.source, &r.source)?;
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
        changes.extend(custom_changes);
        if changes.is_empty() && r.value_is_manual == old.value_is_manual {
            return view::deal(tx, &self.currencies(), cx.principal(), &old).await;
        }
        r.version = next_version(old.version)?;
        r.updated_at = cx.now();
        r.updated_by = cx.actor().user_id().as_uuid();
        r.updated_via = serde_json::to_value(cx.actor()).map_err(unavailable)?;
        repo::save_deal(tx, &r).await?;
        match &step {
            pricing::PriceStep::Keep => {}
            pricing::PriceStep::Remove => pricing::delete_price(tx, r.id).await?,
            pricing::PriceStep::Set(p) => pricing::save_price(tx, r.id, p).await?,
        }
        if old.stage_id != r.stage_id {
            repo::record_stage_entry(tx, r.id, r.stage_id, r.stage_entered_at).await?;
        }
        if changes.contains_key("stage") {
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
        // A hand-set value is a human value (CRM-FR-33); one the pipeline rule derives is not.
        let mut sourced = changes.clone();
        if matches!(patch.value_cents, Some(Some(_))) {
            sourced
                .entry("value_cents".to_owned())
                .or_insert_with(|| FieldChange {
                    from: json!(old.value_cents),
                    to: json!(r.value_cents),
                });
        } else {
            sourced.remove("value_cents");
        }
        if !r.value_is_manual {
            provenance::forget(tx, r.id, ["value_cents"]).await?;
        }
        provenance::apply(tx, cx, r.id, &sourced, &self.source(cx)).await?;
        let acl = acl_snapshot(&r.guard())?;
        self.emit(
            tx,
            "crm.deal.updated",
            &r.key(),
            r.id,
            r.version,
            &DealUpdatedV1 {
                company_id: r.company_id,
                changes: changes.clone(),
            },
            acl.clone(),
            facets(&r),
        )
        .await?;
        if changes.contains_key("stage") && old.stage_id != r.stage_id {
            self.emit(
                tx,
                "crm.deal.stage_changed",
                &r.key(),
                r.id,
                r.version,
                &DealStageChangedV1 {
                    from_stage: old.stage_key.clone(),
                    to_stage: r.stage_key.clone(),
                    from_kind: parse_kind(&old.stage_kind)?,
                    to_kind: parse_kind(&r.stage_kind)?,
                },
                acl.clone(),
                facets(&r),
            )
            .await?;
        }
        if changes.contains_key("owner_id") {
            self.emit(
                tx,
                "crm.deal.owner_changed",
                &r.key(),
                r.id,
                r.version,
                &DealOwnerChangedV1 {
                    from: old.owner_id,
                    to: r.owner_id,
                },
                acl,
                facets(&r),
            )
            .await?;
        }
        let fresh = repo::read_deal(tx, cx.principal(), Which::Id(r.id), false, false).await?;
        view::deal(tx, &self.currencies(), cx.principal(), &fresh).await
    }
}

pub(crate) fn parse_kind(kind: &str) -> Result<StageKind, CrmError> {
    StageKind::parse(kind).ok_or_else(|| unavailable("stage kind"))
}

/// The key of the company's open deal (optionally in one pipeline, other than `except`), when
/// the caller may read it.
pub(crate) async fn open_deal_key(
    tx: &mut Tx,
    cx: &Ctx,
    company: Uuid,
    pipeline: Option<Uuid>,
    except: Option<Uuid>,
) -> Result<Option<String>, Failure> {
    let mut q = sqlx::QueryBuilder::new(format!("{} WHERE d.company_id = ", repo::DEAL_SELECT));
    q.push_bind(company)
        .push(" AND d.status = 'open' AND d.deleted_at IS NULL");
    if let Some(p) = pipeline {
        q.push(" AND d.pipeline_id = ").push_bind(p);
    }
    if let Some(e) = except {
        q.push(" AND d.id <> ").push_bind(e);
    }
    q.push(" AND ");
    repo::visible_deal(&mut q, cx.principal(), "d")?;
    q.push(" LIMIT 1");
    let row = q.build().fetch_optional(&mut **tx).await?;
    row.map(|r| repo::deal_of(&r).map(|d| d.key()))
        .transpose()
        .map_err(Failure::from)
}
