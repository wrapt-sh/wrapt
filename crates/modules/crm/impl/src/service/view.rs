//! Reader DTOs of the stored rows, built for one viewer: provenance, masking of `crm.pii` and
//! the effective relationship (CC4 D4, D6, D7). Mirrored task data is group E's.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};
use sqlx::{QueryBuilder, Row};
use uuid::Uuid;
use wrapt_core::{Actor, id::UserId, principal::Principal};
use wrapt_crm_api::{
    Affiliation, Attribution, BillingStatus, Company, CompanyId, CompanyStatus, CompanySummary,
    Contact, CrmError, Deal, DealId, DealPriceView, DealStatus, DealSummary, Domain, EntityRef,
    Origin, Person, PersonEmail, PersonId, PersonStatus, Pipeline, PipelineId, ProductHealth,
    Relationship, Stage, StageId, StageKind, ValueMode,
};
use wrapt_db::Tx;

use super::{Failure, next, pricing, provenance, unavailable};
use crate::{
    pii::Viewer,
    repo::{self, CompanyRow, DealRow, PersonRow},
};

pub(crate) const ERASED_NAME: &str = "Erased person";

pub(crate) fn attribution(user: Uuid, via: &Value) -> Result<Attribution, CrmError> {
    Ok(Attribution {
        user_id: UserId::from_uuid(user),
        via: serde_json::from_value::<Actor>(via.clone()).map_err(unavailable)?,
    })
}

fn parse<T>(value: Option<T>, what: &'static str) -> Result<T, CrmError> {
    value.ok_or_else(|| unavailable(what))
}

fn custom_map(value: &Value) -> Result<Map<String, Value>, CrmError> {
    value
        .as_object()
        .cloned()
        .ok_or_else(|| unavailable("custom"))
}

fn value_of_custom(custom: &Value, key: &str) -> Value {
    key.strip_prefix("custom.")
        .and_then(|k| custom.get(k))
        .cloned()
        .unwrap_or(Value::Null)
}

pub(crate) fn entity_ref(prefix: &str, number: i64, name: &str) -> EntityRef {
    EntityRef {
        key: format!("{prefix}-{number}"),
        name: name.to_owned(),
    }
}

// ------------------------------------------------------------------------------------ deals

/// The weighted monthly value of an open deal with a monthly value (half up).
pub(crate) fn weighted_of(row: &DealRow) -> Option<i64> {
    let value = row.value_cents?;
    crate::pricing::weighted(value, row.win_probability_pct, row.status == "open")
}

pub(crate) fn deal_summary(row: &DealRow) -> Result<DealSummary, CrmError> {
    Ok(DealSummary {
        id: DealId::from_uuid(row.id),
        key: row.key(),
        status: parse(DealStatus::parse(&row.status), "deal status")?,
        stage: row.stage_key.clone(),
        stage_name: row.stage_name.clone(),
        stage_kind: parse(StageKind::parse(&row.stage_kind), "stage kind")?,
        owner_id: row.owner_id.map(UserId::from_uuid),
        value_cents: row.value_cents,
        value_one_time_cents: row.value_one_time_cents,
        weighted_value_cents: weighted_of(row),
        stage_entered_at: row.stage_entered_at,
        closed_at: row.closed_at,
        lost_reason: row.lost_reason.clone(),
    })
}

pub(crate) async fn deal(
    tx: &mut Tx,
    currencies: &super::project::Currencies,
    p: &Principal,
    row: &DealRow,
) -> Result<Deal, Failure> {
    let next_action = next::viewed(tx, p, &[row.id])
        .await?
        .remove(&row.id)
        .and_then(|v| v.next_action);
    let sources = provenance::load(tx, row.id).await?;
    let fields = provenance::fields(sources, |key| match key {
        "stage" => json!(row.stage_key),
        "owner_id" => json!(row.owner_id),
        "source" => json!(row.source),
        "status" => json!(row.status),
        "value_cents" => json!(row.value_cents),
        "price_id" => json!(row.price_id),
        "quantity" => json!(row.quantity),
        other => value_of_custom(&row.custom, other),
    });
    let rule = pricing::load_rule(tx, currencies, row.pipeline_id).await?;
    let price = pricing::load_price(tx, row.id).await?;
    let company_custom: Value = sqlx::query_scalar("SELECT custom FROM crm.company WHERE id = $1")
        .bind(row.company_id)
        .fetch_one(&mut **tx)
        .await?;
    let computed = pricing::computed(
        &rule,
        &company_custom,
        &row.custom,
        row.quantity,
        price.as_ref(),
    )
    .ok()
    .flatten();
    Ok(Deal {
        id: DealId::from_uuid(row.id),
        key: row.key(),
        reference: row.key(),
        number: row.number,
        version: row.version,
        created_at: row.created_at,
        updated_at: row.updated_at,
        created_by: attribution(row.created_by, &row.created_via)?,
        updated_by: attribution(row.updated_by, &row.updated_via)?,
        deleted_at: row.deleted_at,
        url: format!("/crm/deals/{}", row.key()),
        company: entity_ref("C", row.company_number, &row.company_name),
        company_status: parse(CompanyStatus::parse(&row.company_status), "company status")?,
        pipeline: row.pipeline_slug.clone(),
        stage: row.stage_key.clone(),
        stage_name: row.stage_name.clone(),
        stage_kind: parse(StageKind::parse(&row.stage_kind), "stage kind")?,
        rank: row.rank.clone(),
        status: parse(DealStatus::parse(&row.status), "deal status")?,
        owner_id: row.owner_id.map(UserId::from_uuid),
        source: row.source.clone(),
        value_cents: row.value_cents,
        value_is_manual: row.value_is_manual,
        value_one_time_cents: row.value_one_time_cents,
        computed_value_cents: computed.as_ref().and_then(|c| c.mrr),
        computed_one_time_cents: computed.as_ref().and_then(|c| c.one_time),
        value_overridden: row.value_is_manual && price.is_some() && !rule.manual(),
        weighted_value_cents: weighted_of(row),
        quantity: row.quantity.map(i64::from),
        price: price.as_ref().map(deal_price),
        effective_quantity: if rule.manual() {
            None
        } else {
            pricing::quantity_of(
                &rule,
                &company_custom,
                &row.custom,
                row.quantity,
                price.as_ref(),
            )
        },
        billed_cents: computed.as_ref().and_then(|c| c.billed),
        next_action,
        stage_entered_at: row.stage_entered_at,
        closed_at: row.closed_at,
        lost_reason: row.lost_reason.clone(),
        custom: custom_map(&row.custom)?,
        fields,
        redirected_from: None,
    })
}

pub(crate) fn deal_price(p: &pricing::StoredPrice) -> DealPriceView {
    DealPriceView {
        price_id: p.price_id.clone(),
        product_id: p.product_id.clone(),
        product_name: p.product_name.clone(),
        nickname: p.nickname.clone(),
        currency: p.snapshot.currency.clone(),
        billing_scheme: p.snapshot.billing_scheme.clone(),
        tiers_mode: p.snapshot.tiers_mode.clone(),
        unit_amount_decimal: p.snapshot.unit_amount_decimal.clone(),
        tiers: p
            .snapshot
            .tiers
            .iter()
            .map(|t| wrapt_crm_api::PriceTierView {
                up_to: t.up_to,
                unit_amount_decimal: t.unit_amount_decimal.clone(),
                flat_amount_decimal: t.flat_amount_decimal.clone(),
            })
            .collect(),
        transform_quantity: p.snapshot.transform_quantity.as_ref().map(|t| {
            wrapt_crm_api::PriceTransformView {
                divide_by: t.divide_by,
                round: t.round.clone(),
            }
        }),
        interval: p.snapshot.interval.clone(),
        interval_count: p.snapshot.interval_count,
        price_type: p.snapshot.price_type.clone(),
        quantity_one: p.quantity_one,
        active_in_stripe: p.active_in_stripe,
        snapshotted_at: p.snapshotted_at,
    }
}

// --------------------------------------------------------------------------------- companies

pub(crate) async fn domains(tx: &mut Tx, company: Uuid) -> Result<Vec<Domain>, Failure> {
    let rows = sqlx::query(
        "SELECT domain, is_primary, source FROM crm.company_domain WHERE company_id = $1 \
         ORDER BY is_primary DESC, domain",
    )
    .bind(company)
    .fetch_all(&mut **tx)
    .await?;
    rows.iter()
        .map(|r| {
            Ok(Domain {
                domain: r.try_get("domain")?,
                is_primary: r.try_get("is_primary")?,
                source: r.try_get("source")?,
            })
        })
        .collect::<Result<_, sqlx::Error>>()
        .map_err(Failure::from)
}

pub(crate) async fn company(
    tx: &mut Tx,
    currencies: &super::project::Currencies,
    p: &Principal,
    row: &CompanyRow,
) -> Result<Company, Failure> {
    let deals = repo::company_deals(tx, p, row.id).await?;
    let open = deals.iter().find(|d| d.status == "open");
    let open_dto = match open {
        Some(d) => Some(deal(tx, currencies, p, d).await?),
        None => None,
    };
    let contacts = contacts_of(tx, p, row.id).await?;
    let sources = provenance::load(tx, row.id).await?;
    let fields = provenance::fields(sources, |key| match key {
        "name" => json!(row.name),
        "website" => json!(row.website),
        "owner_id" => json!(row.owner_id),
        "source" => json!(row.source),
        "relationship" => json!(row.relationship),
        "status" => json!(row.status),
        other => value_of_custom(&row.custom, other),
    });
    let revenue = crate::signals::holds_revenue(p);
    let summary = sqlx::query(
        "SELECT last_activity_at, last_meeting_at, next_meeting_at, web_views_7d, web_people_7d, \
         product_active_users_7d, product_health, mrr_cents, mrr_currency, seats, plan, \
         billing_status, paying_since, customer_of FROM crm.company_summary WHERE company_id = $1",
    )
    .bind(row.id)
    .fetch_optional(&mut **tx)
    .await?
    .map(|r| summary_of(&r, revenue))
    .transpose()?;
    let relationship = match row.relationship.as_deref() {
        Some(r) => Some(parse(Relationship::parse(r), "relationship")?),
        None if open.is_some() => Some(Relationship::Prospect),
        None => None,
    };
    let pii_masked = contacts.iter().any(|c| c.pii_masked);
    Ok(Company {
        id: CompanyId::from_uuid(row.id),
        key: row.key(),
        reference: row.key(),
        number: row.number,
        version: row.version,
        created_at: row.created_at,
        updated_at: row.updated_at,
        created_by: attribution(row.created_by, &row.created_via)?,
        updated_by: attribution(row.updated_by, &row.updated_via)?,
        deleted_at: row.deleted_at,
        url: format!("/crm/companies/{}", row.key()),
        name: row.name.clone(),
        status: parse(CompanyStatus::parse(&row.status), "company status")?,
        owner_id: row.owner_id.map(UserId::from_uuid),
        website: row.website.clone(),
        source: row.source.clone(),
        origin: parse(Origin::parse(&row.origin), "origin")?,
        relationship,
        custom: custom_map(&row.custom)?,
        fields,
        domains: domains(tx, row.id).await?,
        deal: open_dto,
        deals: deals
            .iter()
            .map(deal_summary)
            .collect::<Result<_, CrmError>>()?,
        contacts,
        summary,
        accounts: crate::signals::accounts_of(tx, row.id, false).await?,
        pii_masked,
        redirected_from: None,
    })
}

// ------------------------------------------------------------------------------------ people

fn person_name(full_name: Option<&str>, status: &str) -> String {
    match (full_name, status) {
        (Some(name), _) => name.to_owned(),
        (None, _) => ERASED_NAME.to_owned(),
    }
}

async fn emails_of(
    tx: &mut Tx,
    people: &[Uuid],
    viewer: Viewer,
) -> Result<BTreeMap<Uuid, Vec<PersonEmail>>, Failure> {
    let rows = sqlx::query(
        "SELECT person_id, email, is_primary FROM crm.person_email WHERE person_id = ANY($1) \
         ORDER BY is_primary DESC, email",
    )
    .bind(people)
    .fetch_all(&mut **tx)
    .await?;
    let mut out: BTreeMap<Uuid, Vec<PersonEmail>> = BTreeMap::new();
    for r in rows {
        let email: String = r.try_get("email")?;
        out.entry(r.try_get("person_id")?)
            .or_default()
            .push(PersonEmail {
                email: viewer.email(&email),
                primary: r.try_get("is_primary")?,
            });
    }
    Ok(out)
}

fn contact_of(
    r: &sqlx::postgres::PgRow,
    emails: Vec<PersonEmail>,
    viewer: Viewer,
) -> Result<Contact, Failure> {
    let number: i64 = r.try_get("number")?;
    let full_name: Option<String> = r.try_get("full_name")?;
    let status: String = r.try_get("status")?;
    let phone: Option<String> = r.try_get("phone")?;
    let linkedin: Option<String> = r.try_get("linkedin_url")?;
    let any = !emails.is_empty() || phone.is_some() || linkedin.is_some();
    Ok(Contact {
        person: entity_ref("P", number, &person_name(full_name.as_deref(), &status)),
        person_id: PersonId::from_uuid(r.try_get("person_id")?),
        title: r.try_get("title")?,
        is_primary_contact: r.try_get("is_primary_contact")?,
        is_current: r.try_get("is_current")?,
        emails,
        phone: viewer.phone(phone.as_deref()),
        linkedin_url: viewer.linkedin(linkedin.as_deref()),
        pii_masked: viewer.masked(any),
        last_meeting_at: r.try_get("last_meeting_at")?,
    })
}

const CONTACT_SELECT: &str = "SELECT a.person_id, a.title, a.is_primary_contact, a.is_current, pe.number, \
     pe.full_name, pe.status, pe.phone, pe.linkedin_url, pe.last_meeting_at \
     FROM crm.affiliation a JOIN crm.person pe ON pe.id = a.person_id WHERE pe.deleted_at IS NULL AND ";

/// The readable contacts of a company, primary first.
pub(crate) async fn contacts_of(
    tx: &mut Tx,
    p: &Principal,
    company: Uuid,
) -> Result<Vec<Contact>, Failure> {
    let viewer = Viewer::of(p);
    let mut q = QueryBuilder::new(CONTACT_SELECT);
    q.push("a.company_id = ").push_bind(company).push(" AND ");
    repo::visible(&mut q, p, "pe")?;
    q.push(" ORDER BY a.is_primary_contact DESC, a.is_current DESC, pe.full_name NULLS LAST, pe.number");
    let rows = q.build().fetch_all(&mut **tx).await?;
    let ids: Vec<Uuid> = rows
        .iter()
        .map(|r| r.try_get("person_id"))
        .collect::<Result<_, _>>()?;
    let mut emails = emails_of(tx, &ids, viewer).await?;
    rows.iter()
        .zip(ids)
        .map(|(r, id)| contact_of(r, emails.remove(&id).unwrap_or_default(), viewer))
        .collect()
}

/// One contact of a company.
pub(crate) async fn contact(
    tx: &mut Tx,
    p: &Principal,
    company: Uuid,
    person: Uuid,
) -> Result<Contact, Failure> {
    let viewer = Viewer::of(p);
    let mut q = QueryBuilder::new(CONTACT_SELECT);
    q.push("a.company_id = ")
        .push_bind(company)
        .push(" AND a.person_id = ")
        .push_bind(person)
        .push(" AND ");
    repo::visible(&mut q, p, "pe")?;
    let row = q
        .build()
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(CrmError::NotFound)?;
    let mut emails = emails_of(tx, &[person], viewer).await?;
    contact_of(&row, emails.remove(&person).unwrap_or_default(), viewer)
}

pub(crate) async fn person(tx: &mut Tx, p: &Principal, row: &PersonRow) -> Result<Person, Failure> {
    let viewer = Viewer::of(p);
    let mut emails = emails_of(tx, &[row.id], viewer).await?;
    let emails = emails.remove(&row.id).unwrap_or_default();
    let mut q = QueryBuilder::new(
        "SELECT a.title, a.is_primary_contact, a.is_current, c.number, c.name \
         FROM crm.affiliation a JOIN crm.company c ON c.id = a.company_id WHERE c.deleted_at IS NULL AND a.person_id = ",
    );
    q.push_bind(row.id).push(" AND ");
    repo::visible(&mut q, p, "c")?;
    q.push(" ORDER BY a.is_current DESC, a.is_primary_contact DESC, c.name, c.number");
    let companies = q
        .build()
        .fetch_all(&mut **tx)
        .await?
        .iter()
        .map(|r| {
            Ok(Affiliation {
                company: entity_ref("C", r.try_get("number")?, &r.try_get::<String, _>("name")?),
                title: r.try_get("title")?,
                is_primary_contact: r.try_get("is_primary_contact")?,
                is_current: r.try_get("is_current")?,
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()?;
    let any = !emails.is_empty() || row.phone.is_some() || row.linkedin_url.is_some();
    let sources = provenance::load(tx, row.id).await?;
    let mut fields = provenance::fields(sources, |key| match key {
        "full_name" => json!(row.full_name),
        "phone" => viewer
            .phone(row.phone.as_deref())
            .map_or(Value::Null, Value::String),
        "linkedin_url" => viewer
            .linkedin(row.linkedin_url.as_deref())
            .map_or(Value::Null, Value::String),
        "title" => json!(row.title),
        "status" => json!(row.status),
        other => value_of_custom(&row.custom, other),
    });
    // The emails' source guards their overwrite; the addresses themselves are listed apart.
    fields.remove("emails");
    Ok(Person {
        id: PersonId::from_uuid(row.id),
        key: row.key(),
        reference: row.key(),
        number: row.number,
        version: row.version,
        created_at: row.created_at,
        updated_at: row.updated_at,
        created_by: attribution(row.created_by, &row.created_via)?,
        updated_by: attribution(row.updated_by, &row.updated_via)?,
        url: format!("/crm/people/{}", row.key()),
        full_name: Some(person_name(row.full_name.as_deref(), &row.status)),
        status: parse(PersonStatus::parse(&row.status), "person status")?,
        origin: parse(Origin::parse(&row.origin), "origin")?,
        emails,
        phone: viewer.phone(row.phone.as_deref()),
        linkedin_url: viewer.linkedin(row.linkedin_url.as_deref()),
        pii_masked: viewer.masked(any),
        companies,
        last_meeting_at: row.last_meeting_at,
        custom: custom_map(&row.custom)?,
        fields,
        redirected_from: None,
    })
}

// ---------------------------------------------------------------------------------- pipelines

pub(crate) async fn pipeline(tx: &mut Tx, id: Uuid) -> Result<Pipeline, Failure> {
    let r = sqlx::query(
        "SELECT id, slug, name, value_mode, unit_field_key, lost_reasons, \
         lead_user_id, version FROM crm.pipeline WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await?;
    let stages = sqlx::query(
        "SELECT id, key, name, position, kind FROM crm.stage WHERE pipeline_id = $1 ORDER BY position",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await?
    .iter()
    .map(|s| {
        Ok(Stage {
            id: StageId::from_uuid(s.try_get("id")?),
            key: s.try_get("key")?,
            name: s.try_get("name")?,
            position: s.try_get("position")?,
            kind: parse(
                StageKind::parse(&s.try_get::<String, _>("kind")?),
                "stage kind",
            )?,
        })
    })
    .collect::<Result<Vec<_>, Failure>>()?;
    Ok(Pipeline {
        id: PipelineId::from_uuid(r.try_get("id")?),
        slug: r.try_get("slug")?,
        name: r.try_get("name")?,
        value_mode: parse(
            ValueMode::parse(&r.try_get::<String, _>("value_mode")?),
            "value mode",
        )?,
        unit_field_key: r.try_get("unit_field_key")?,
        lost_reasons: r.try_get("lost_reasons")?,
        lead_user_id: r
            .try_get::<Option<Uuid>, _>("lead_user_id")?
            .map(UserId::from_uuid),
        version: r.try_get("version")?,
        stages,
        pricing: pricing::read_rule(tx, id).await?,
    })
}

fn count(row: &sqlx::postgres::PgRow, column: &str) -> Result<Option<u32>, sqlx::Error> {
    Ok(row
        .try_get::<Option<i64>, _>(column)?
        .and_then(|n| u32::try_from(n).ok()))
}

/// The summary row as the viewer may read it: the money columns (MRR, currency, seats, plan,
/// billing status, paying since) need `dc:revenue`; the customer-of labels are CRM data.
fn only<T>(on: bool, v: Option<T>) -> Option<T> {
    if on { v } else { None }
}

fn summary_of(r: &sqlx::postgres::PgRow, revenue: bool) -> Result<CompanySummary, sqlx::Error> {
    let customer_of: Value = r.try_get("customer_of")?;
    Ok(CompanySummary {
        last_activity_at: r.try_get("last_activity_at")?,
        last_meeting_at: r.try_get("last_meeting_at")?,
        next_meeting_at: r.try_get("next_meeting_at")?,
        web_views_7d: count(r, "web_views_7d")?,
        web_people_7d: count(r, "web_people_7d")?,
        product_active_users_7d: count(r, "product_active_users_7d")?,
        product_health: r
            .try_get::<Option<String>, _>("product_health")?
            .as_deref()
            .and_then(ProductHealth::parse),
        mrr_cents: only(revenue, r.try_get("mrr_cents")?),
        mrr_currency: only(revenue, r.try_get("mrr_currency")?),
        seats: if revenue { count(r, "seats")? } else { None },
        plan: only(revenue, r.try_get("plan")?),
        billing_status: only(
            revenue,
            r.try_get::<Option<String>, _>("billing_status")?
                .as_deref()
                .and_then(BillingStatus::parse),
        ),
        paying_since: only(revenue, r.try_get("paying_since")?),
        customer_of: customer_of
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect(),
    })
}
