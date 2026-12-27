//! Collection reads (CC4 D5, C1): companies, deals and people through the platform query runner.
//! Visibility and lifecycle come from the registry; the service adds its base filters, the
//! viewer-scoped task list for the next-action fields and the per-viewer card data.

use sqlx::{Row, postgres::PgRow};
use wrapt_authz::Action;
use wrapt_core::{
    Ctx, ErrorCode,
    id::UserId,
    query::{Condition, Filter, Op, QueryRequest, Value},
};
use wrapt_crm_api::{
    CompanyId, CompanyRow, CompanyStatus, CompanyView, DealCard, DealId, DealStatus, EntityRef,
    PersonId, PersonRow, PersonStatus, Relationship,
};
use wrapt_db::Tx;
use wrapt_http::{
    ApiError,
    query::{self, QueryResult, RunInputs, RunOptions},
};

use super::{Failure, next, project::Scope, view::ERASED_NAME};
use crate::{
    SCHEMA,
    fields::{self, BOARD_COMPANY_SELECT, COMPANY_SELECT, DEAL_CARD_SELECT, PERSON_SELECT},
    http::{failure, problem},
    pii::Viewer,
    views,
};

pub(crate) fn field_cond(field: &str, op: Op, value: Value) -> Filter {
    Filter::Condition(Condition {
        field: field.to_owned(),
        op,
        value,
    })
}

/// The base condition that keeps a collection to its project. It depends on the
/// resolved scope alone, not on authorization, so a caller who is a member of two projects and
/// names one sees only that one's rows. `None` when the scope is every project.
pub(crate) fn project_filter(scope: &Scope) -> Option<Filter> {
    match scope {
        Scope::Any => None,
        Scope::One(id) => Some(field_cond("project", Op::Eq, Value::String(id.to_string()))),
        // A caller of no project reads nothing: an empty `in` is not a valid filter.
        Scope::Many(ids) if ids.is_empty() => Some(field_cond(
            "project",
            Op::Eq,
            Value::String(uuid::Uuid::nil().to_string()),
        )),
        Scope::Many(ids) => Some(field_cond(
            "project",
            Op::In,
            Value::List(
                ids.iter()
                    .map(|id| wrapt_core::query::Scalar::String(id.to_string()))
                    .collect(),
            ),
        )),
    }
}

/// ANDs filters; `None` for no filters.
pub(crate) fn all(filters: impl IntoIterator<Item = Filter>) -> Option<Filter> {
    let mut terms: Vec<Filter> = filters.into_iter().collect();
    match terms.len() {
        0 => None,
        1 => terms.pop(),
        _ => Some(Filter::And { and: terms }),
    }
}

/// Whether the filter has a condition on `field`.
fn mentions(filter: &Filter, field: &str) -> bool {
    match filter {
        Filter::Condition(c) => c.field == field,
        Filter::And { and: children } | Filter::Or { or: children } => {
            children.iter().any(|f| mentions(f, field))
        }
    }
}

pub(crate) fn invalid_query(detail: impl Into<String>) -> ApiError {
    ApiError::from_code(ErrorCode::InvalidQuery).with_detail(detail.into())
}

fn decode(what: &str) -> sqlx::Error {
    sqlx::Error::Decode(what.to_owned().into())
}

fn company_row(row: &PgRow) -> Result<CompanyRow, sqlx::Error> {
    let number: i64 = row.try_get("number")?;
    let status: String = row.try_get("status")?;
    let relationship: Option<String> = row.try_get("relationship")?;
    Ok(CompanyRow {
        id: CompanyId::from_uuid(row.try_get("id")?),
        key: format!("C-{number}"),
        name: row.try_get("name")?,
        status: CompanyStatus::parse(&status).ok_or_else(|| decode("company status"))?,
        owner_id: row
            .try_get::<Option<uuid::Uuid>, _>("owner_id")?
            .map(UserId::from_uuid),
        relationship: relationship
            .as_deref()
            .map(|r| Relationship::parse(r).ok_or_else(|| decode("relationship")))
            .transpose()?,
        primary_domain: row.try_get("primary_domain")?,
        deal: row.try_get("open_deal")?,
        stage: row.try_get("open_stage")?,
        value_cents: row.try_get("open_value_cents")?,
        value_one_time_cents: row.try_get("open_one_time_cents")?,
        weighted_value_cents: row.try_get("open_weighted_cents")?,
        next_action: None,
        closed_deal: row.try_get("closed_deal")?,
        closed_stage: row.try_get("closed_stage")?,
        use_cases: row
            .try_get::<Option<Vec<String>>, _>("use_cases")?
            .unwrap_or_default(),
        seats: row.try_get("seats")?,
        last_activity_at: row.try_get("last_activity_at")?,
        last_meeting_at: row.try_get("last_meeting_at")?,
        next_meeting_at: row.try_get("next_meeting_at")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
        signals: wrapt_crm_api::SignalCounts { new: 0, total: 0 },
        revenue: None,
    })
}

/// A card without the per-viewer parts, which `enrich` fills.
pub(crate) fn deal_card(row: &PgRow) -> Result<DealCard, sqlx::Error> {
    let number: i64 = row.try_get("number")?;
    let company_number: i64 = row.try_get("company_number")?;
    let status: String = row.try_get("status")?;
    let mut card = DealCard {
        id: DealId::from_uuid(row.try_get("id")?),
        deal: format!("D-{number}"),
        status: DealStatus::parse(&status).ok_or_else(|| decode("deal status"))?,
        stage: row.try_get("stage_key")?,
        closed_at: row.try_get("closed_at")?,
        version: row.try_get("version")?,
        rank: row.try_get("rank")?,
        company: format!("C-{company_number}"),
        company_name: row.try_get("company_name")?,
        owner_id: row
            .try_get::<Option<uuid::Uuid>, _>("owner_id")?
            .map(UserId::from_uuid),
        seats: row.try_get("seats")?,
        value_cents: row.try_get("value_cents")?,
        value_one_time_cents: None,
        computed_value_cents: None,
        computed_one_time_cents: None,
        value_overridden: false,
        quantity: None,
        price: None,
        effective_quantity: None,
        billed_cents: None,
        weighted_value_cents: None,
        use_cases: row
            .try_get::<Option<Vec<String>>, _>("use_cases")?
            .unwrap_or_default(),
        next_action: None,
        existing_customer: false,
        customer_badge: None,
        stage_entered_at: row.try_get("stage_entered_at")?,
        lost_reason: row.try_get("lost_reason")?,
        meeting_count: 0,
        task_count: 0,
        signal: None,
        revenue: None,
    };
    set_customer(
        &mut card,
        row.try_get::<Option<bool>, _>("existing_customer")?
            .unwrap_or(false),
    );
    Ok(card)
}

/// The badge text of an existing customer.
const CUSTOMER_BADGE: &str = "Customer";

/// Sets the company flag and the badge of a card.
fn set_customer(card: &mut DealCard, existing: bool) {
    card.existing_customer = existing;
    card.customer_badge = existing.then(|| CUSTOMER_BADGE.to_owned());
}

fn person_row(viewer: Viewer) -> impl FnMut(&PgRow) -> Result<PersonRow, sqlx::Error> {
    move |row| {
        let number: i64 = row.try_get("number")?;
        let status: String = row.try_get("status")?;
        let name: Option<String> = row.try_get("full_name")?;
        let company = row
            .try_get::<Option<i64>, _>("company_number")?
            .zip(row.try_get::<Option<String>, _>("company_name")?)
            .map(|(n, name)| EntityRef {
                key: format!("C-{n}"),
                name,
            });
        Ok(PersonRow {
            id: PersonId::from_uuid(row.try_get("id")?),
            key: format!("P-{number}"),
            full_name: Some(name.unwrap_or_else(|| ERASED_NAME.to_owned())),
            title: row.try_get("title")?,
            company,
            status: PersonStatus::parse(&status).ok_or_else(|| decode("person status"))?,
            last_meeting_at: row.try_get("last_meeting_at")?,
            created_at: row.try_get("created_at")?,
            pii_masked: viewer.masked(row.try_get("has_email")?),
            email: row
                .try_get::<Option<String>, _>("primary_email")?
                .map(|e| viewer.email(&e)),
        })
    }
}

/// Fills the per-viewer parts of every card in `result`.
pub(crate) async fn enrich_cards(
    tx: &mut Tx,
    currencies: &super::project::Currencies,
    cx: &Ctx,
    result: &mut QueryResult<DealCard>,
) -> Result<(), Failure> {
    let cards: Vec<&mut DealCard> = match result {
        QueryResult::Page(p) => p.items.iter_mut().collect(),
        QueryResult::Grouped(p) => p
            .groups
            .iter_mut()
            .flat_map(|g| g.items.iter_mut())
            .collect(),
    };
    enrich(tx, currencies, cx, cards).await
}

pub(crate) async fn enrich(
    tx: &mut Tx,
    currencies: &super::project::Currencies,
    cx: &Ctx,
    mut cards: Vec<&mut DealCard>,
) -> Result<(), Failure> {
    super::pricing::price_cards(tx, currencies, cards.iter_mut().map(|c| &mut **c).collect())
        .await?;
    let ids: Vec<uuid::Uuid> = cards.iter().map(|c| c.id.as_uuid()).collect();
    let mut viewed = next::viewed(tx, cx.principal(), &ids).await?;
    let companies: std::collections::HashMap<uuid::Uuid, uuid::Uuid> =
        sqlx::query_as("SELECT id, company_id FROM crm.deal WHERE id = ANY($1)")
            .bind(&ids)
            .fetch_all(&mut **tx)
            .await?
            .into_iter()
            .collect();
    let company_ids: Vec<uuid::Uuid> = companies.values().copied().collect();
    let lines = super::Service::signal_lines(tx, cx.principal(), &company_ids).await?;
    let revenue = super::Service::revenue_lines(tx, cx.principal(), &company_ids).await?;
    for card in cards {
        if let Some(v) = viewed.remove(&card.id.as_uuid()) {
            card.next_action = v.next_action;
            card.task_count = v.task_count;
            card.meeting_count = v.meeting_count;
        }
        if let Some(company) = companies.get(&card.id.as_uuid()) {
            // Several cards of one company (an open and a closed deal) share its lines.
            card.signal = lines.get(company).cloned();
            card.revenue = revenue.get(company).cloned();
        }
    }
    Ok(())
}

/// A board card read without its company parts, and the company it belongs to.
pub(crate) struct BoardRow {
    pub(crate) card: DealCard,
    pub(crate) company_id: uuid::Uuid,
}

/// Maps a row of the grouped board statement ([`fields::BOARD_GROUPED_SELECT`]); the company's
/// number, name, seat count, use cases and customer flag follow in [`enrich_board`].
pub(crate) fn board_row(row: &PgRow) -> Result<BoardRow, sqlx::Error> {
    let number: i64 = row.try_get("number")?;
    let status: String = row.try_get("status")?;
    Ok(BoardRow {
        card: DealCard {
            id: DealId::from_uuid(row.try_get("id")?),
            deal: format!("D-{number}"),
            status: DealStatus::parse(&status).ok_or_else(|| decode("deal status"))?,
            stage: row.try_get("stage_key")?,
            closed_at: row.try_get("closed_at")?,
            version: row.try_get("version")?,
            rank: row.try_get("rank")?,
            company: String::new(),
            company_name: String::new(),
            owner_id: row
                .try_get::<Option<uuid::Uuid>, _>("owner_id")?
                .map(UserId::from_uuid),
            seats: None,
            value_cents: row.try_get("value_cents")?,
            value_one_time_cents: None,
            computed_value_cents: None,
            computed_one_time_cents: None,
            value_overridden: false,
            quantity: None,
            price: None,
            effective_quantity: None,
            billed_cents: None,
            weighted_value_cents: None,
            use_cases: Vec::new(),
            next_action: None,
            existing_customer: false,
            customer_badge: None,
            stage_entered_at: row.try_get("stage_entered_at")?,
            lost_reason: row.try_get("lost_reason")?,
            meeting_count: 0,
            task_count: 0,
            signal: None,
            revenue: None,
        },
        company_id: row.try_get("company_id")?,
    })
}

/// Fills the company parts and the per-viewer parts of every board card with one pass: one
/// statement for the companies, one for the viewer's next actions and counts, one each for the
/// signal and revenue lines. The company ids come from the cards' rows, so no lookup of them.
pub(crate) async fn enrich_board(
    tx: &mut Tx,
    currencies: &super::project::Currencies,
    cx: &Ctx,
    mut rows: Vec<&mut BoardRow>,
) -> Result<(), Failure> {
    if rows.is_empty() {
        return Ok(());
    }
    super::pricing::price_cards(
        tx,
        currencies,
        rows.iter_mut().map(|r| &mut r.card).collect(),
    )
    .await?;
    let ids: Vec<uuid::Uuid> = rows.iter().map(|r| r.card.id.as_uuid()).collect();
    let mut company_ids: Vec<uuid::Uuid> = rows.iter().map(|r| r.company_id).collect();
    company_ids.sort_unstable();
    company_ids.dedup();
    let mut viewed = next::viewed(tx, cx.principal(), &ids).await?;
    let companies: Vec<PgRow> = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {BOARD_COMPANY_SELECT} FROM crm.company dc WHERE dc.id = ANY($1)"
    )))
    .bind(&company_ids)
    .fetch_all(&mut **tx)
    .await?;
    let mut parts = std::collections::HashMap::new();
    for c in &companies {
        let id: uuid::Uuid = c.try_get("id")?;
        parts.insert(id, c);
    }
    let lines = super::Service::signal_lines(tx, cx.principal(), &company_ids).await?;
    let revenue = super::Service::revenue_lines(tx, cx.principal(), &company_ids).await?;
    for row in rows {
        let card = &mut row.card;
        if let Some(v) = viewed.remove(&card.id.as_uuid()) {
            card.next_action = v.next_action;
            card.task_count = v.task_count;
            card.meeting_count = v.meeting_count;
        }
        if let Some(c) = parts.get(&row.company_id) {
            let number: i64 = c.try_get("number")?;
            card.company = format!("C-{number}");
            card.company_name = c.try_get("name")?;
            card.seats = c.try_get("seats")?;
            card.use_cases = c
                .try_get::<Option<Vec<String>>, _>("use_cases")?
                .unwrap_or_default();
            set_customer(
                card,
                c.try_get::<Option<bool>, _>("existing_customer")?
                    .unwrap_or(false),
            );
        }
        card.signal = lines.get(&row.company_id).cloned();
        card.revenue = revenue.get(&row.company_id).cloned();
    }
    Ok(())
}

/// Fills each row's next action from its open deal, as the viewer may see it (the same path as
/// the board cards, so a task the viewer cannot read is never shown).
async fn company_next_actions(
    tx: &mut Tx,
    cx: &Ctx,
    rows: Vec<&mut CompanyRow>,
) -> Result<(), Failure> {
    let numbers: Vec<i64> = rows
        .iter()
        .filter_map(|r| r.deal.as_deref()?.strip_prefix("D-")?.parse().ok())
        .collect();
    if numbers.is_empty() {
        return Ok(());
    }
    let ids: Vec<(i64, uuid::Uuid)> =
        sqlx::query_as("SELECT number, id FROM crm.deal WHERE number = ANY($1)")
            .bind(&numbers)
            .fetch_all(&mut **tx)
            .await?;
    let ids: std::collections::HashMap<i64, uuid::Uuid> = ids.into_iter().collect();
    let all: Vec<uuid::Uuid> = ids.values().copied().collect();
    let mut viewed = next::viewed(tx, cx.principal(), &all).await?;
    for row in rows {
        let id = row
            .deal
            .as_deref()
            .and_then(|d| d.strip_prefix("D-")?.parse::<i64>().ok())
            .and_then(|n| ids.get(&n));
        if let Some(v) = id.and_then(|id| viewed.remove(id)) {
            row.next_action = v.next_action;
        }
    }
    Ok(())
}

/// Fills each row's signal counts and revenue line, as the viewer may read them.
async fn company_signals(tx: &mut Tx, cx: &Ctx, rows: Vec<&mut CompanyRow>) -> Result<(), Failure> {
    let ids: Vec<uuid::Uuid> = rows.iter().map(|r| r.id.as_uuid()).collect();
    let counts = super::Service::signal_counts(tx, cx.principal(), &ids).await?;
    let revenue = super::Service::revenue_lines(tx, cx.principal(), &ids).await?;
    for row in rows {
        let id = row.id.as_uuid();
        row.signals = counts
            .get(&id)
            .copied()
            .unwrap_or(wrapt_crm_api::SignalCounts { new: 0, total: 0 });
        row.revenue = revenue.get(&id).cloned();
    }
    Ok(())
}

impl super::Service {
    fn inputs<'a>(cx: &'a Ctx) -> RunInputs<'a> {
        RunInputs {
            principal: cx.principal(),
            me: cx.principal().user_id,
            now: cx.now(),
        }
    }

    fn read_access(&self, cx: &Ctx) -> Result<(), ApiError> {
        self.module_access(cx, Action::Read).map_err(problem)
    }

    /// The company list views.
    pub(crate) fn company_views(&self, cx: &Ctx) -> Result<Vec<CompanyView>, ApiError> {
        self.read_access(cx)?;
        Ok(views::list())
    }

    /// Companies the viewer can read, in `view` (no view means no view filter).
    pub(crate) async fn list_companies(
        &self,
        cx: &Ctx,
        request: QueryRequest,
        view: Option<&str>,
    ) -> Result<QueryResult<CompanyRow>, ApiError> {
        self.read_access(cx)?;
        let base = match view {
            Some(v) => Some(views::filter(v).ok_or_else(|| {
                invalid_query(format!(
                    "unknown company view; valid views: {}",
                    views::keys().join(", ")
                ))
            })?),
            None => None,
        };
        let scope = self.collection(cx).await.map_err(problem)?;
        let base = all(base
            .into_iter()
            .chain(Some(field_cond("adopted", Op::Eq, Value::Bool(true))))
            .chain(project_filter(&scope)));
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await?;
        let mut result = query::run_with(
            &mut tx,
            &self.deps.graph,
            fields::companies(),
            &request,
            &Self::inputs(cx),
            RunOptions {
                zone: None,
                base_filter: base.as_ref(),
            },
            COMPANY_SELECT,
            company_row,
        )
        .await?;
        let rows: Vec<&mut CompanyRow> = match &mut result {
            QueryResult::Page(p) => p.items.iter_mut().collect(),
            QueryResult::Grouped(p) => p
                .groups
                .iter_mut()
                .flat_map(|g| g.items.iter_mut())
                .collect(),
        };
        company_next_actions(&mut tx, cx, rows)
            .await
            .map_err(failure)?;
        let rows: Vec<&mut CompanyRow> = match &mut result {
            QueryResult::Page(p) => p.items.iter_mut().collect(),
            QueryResult::Grouped(p) => p
                .groups
                .iter_mut()
                .flat_map(|g| g.items.iter_mut())
                .collect(),
        };
        company_signals(&mut tx, cx, rows).await.map_err(failure)?;
        Ok(result)
    }

    /// Deals the viewer can read, with their per-viewer card data.
    pub(crate) async fn list_deals(
        &self,
        cx: &Ctx,
        request: QueryRequest,
    ) -> Result<QueryResult<DealCard>, ApiError> {
        self.read_access(cx)?;
        let scope = self.collection(cx).await.map_err(problem)?;
        let base = all([field_cond("company_readable", Op::Eq, Value::Bool(true))]
            .into_iter()
            .chain(project_filter(&scope)));
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await?;
        next::scope_to_viewer(&mut tx, cx.principal())
            .await
            .map_err(failure)?;
        let mut result = query::run_with(
            &mut tx,
            &self.deps.graph,
            fields::deals(),
            &request,
            &Self::inputs(cx),
            RunOptions {
                zone: None,
                base_filter: base.as_ref(),
            },
            DEAL_CARD_SELECT,
            deal_card,
        )
        .await?;
        enrich_cards(&mut tx, &self.currencies(), cx, &mut result)
            .await
            .map_err(failure)?;
        Ok(result)
    }

    /// People the viewer can read. Erased persons are excluded unless the query names `status`.
    pub(crate) async fn list_people(
        &self,
        cx: &Ctx,
        request: QueryRequest,
    ) -> Result<QueryResult<PersonRow>, ApiError> {
        self.read_access(cx)?;
        let base = (!request
            .filter
            .as_ref()
            .is_some_and(|f| mentions(f, "status")))
        .then(|| field_cond("status", Op::Neq, Value::String("erased".into())));
        let scope = self.collection(cx).await.map_err(problem)?;
        let base = all(base
            .into_iter()
            .chain(Some(field_cond("adopted", Op::Eq, Value::Bool(true))))
            .chain(project_filter(&scope)));
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await?;
        query::run_with(
            &mut tx,
            &self.deps.graph,
            fields::people(),
            &request,
            &Self::inputs(cx),
            RunOptions {
                zone: None,
                base_filter: base.as_ref(),
            },
            PERSON_SELECT,
            person_row(Viewer::of(cx.principal())),
        )
        .await
    }
}
