//! Reader DTOs. Emails, phones and LinkedIn URLs are masked for a viewer without `dc:crm.pii`
//! (`pii_masked: true`); mirrored task data is computed per viewer.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use utoipa::ToSchema;
use wrapt_core::id::UserId;
use wrapt_core::{Actor, Date, Timestamp, Version};

use crate::{
    BillingStatus, CompanyId, CompanyStatus, DealId, DealStatus, Evidence, FieldEntity,
    NextActionKind, Origin, PersonId, PersonStatus, PipelineId, PricingMode, ProductHealth,
    Relationship, SourceKind, StageId, StageKind, SubjectKind, SuggestionState, ValueMode,
};

/// Who changed an entity and through which actor (ADR-0004).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Attribution {
    /// The accountable person or system user.
    pub user_id: UserId,
    /// The actor that performed the write.
    pub via: Actor,
}

/// Where the current value of a field came from (CRM-FR-11).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Provenance {
    /// The kind of source.
    pub kind: SourceKind,
    /// The run, import or vendor that produced the value.
    pub source_ref: Option<String>,
    /// When the value was applied.
    pub applied_at: Timestamp,
    /// Who applied it; an agent actor names the agent and its thread.
    pub applied_by: Actor,
    /// Producer confidence, when supplied.
    pub confidence: Option<f64>,
    /// The review item that approved it, if any.
    pub proposal_ref: Option<String>,
}

/// A field value with its provenance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct FieldValue {
    /// The current value (masked when it is `crm.pii` and the viewer lacks the class).
    pub value: Value,
    /// Its source; absent for values that were never written through a provenance-tracked path.
    pub source: Option<Provenance>,
}

/// A short reference to another entity, readable by the viewer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct EntityRef {
    /// The human key, `C-n`, `P-n` or `D-n`.
    pub key: String,
    /// The display name (company name, person name, or company name for a deal).
    pub name: String,
}

/// A domain of a company.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Domain {
    /// The registrable domain, ASCII.
    pub domain: String,
    /// The company's primary domain.
    pub is_primary: bool,
    /// How the domain was added.
    pub source: String,
}

/// A pipeline stage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Stage {
    /// The id.
    pub id: StageId,
    /// The stable key used by the DSL and URLs.
    pub key: String,
    /// The renamable name, 1 to 40 characters.
    pub name: String,
    /// Left-to-right position.
    pub position: i64,
    /// What the stage means.
    pub kind: StageKind,
}

/// A pipeline with its stages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Pipeline {
    /// The id.
    pub id: PipelineId,
    /// The stable slug.
    pub slug: String,
    /// The name.
    pub name: String,
    /// How a deal's value is computed.
    pub value_mode: ValueMode,
    /// The custom field a Stripe pipeline counts (the deal's quantity).
    pub unit_field_key: Option<String>,
    /// Lost reasons offered on closing.
    pub lost_reasons: Vec<String>,
    /// Receives reminders for unowned deals (CRM-FR-16).
    pub lead_user_id: Option<UserId>,
    /// Optimistic-concurrency version.
    pub version: Version,
    /// The stages in position order.
    pub stages: Vec<Stage>,
    /// The pricing rule (ADR-0111): the mode, the counted field and unit wording, the offered
    /// Stripe products and prices and the win probability of each open stage.
    #[serde(default)]
    pub pricing: PricingRule,
}

/// The counted field of a pipeline: the integer custom field whose value is a deal's quantity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CountedField {
    /// Whether the field is on the company or on the deal.
    pub entity: FieldEntity,
    /// The custom field key.
    pub key: String,
}

/// A Stripe product, or one price of it, that a pipeline offers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PricingOffer {
    /// The Stripe product id.
    pub product_id: String,
    /// One price of the product; absent offers every eligible price of the product, later ones
    /// included.
    #[serde(default)]
    pub price_id: Option<String>,
    /// Whether the price counts one unit (a plan, quantity 1) instead of the counted field.
    #[serde(default)]
    pub quantity_one: bool,
}

/// A pipeline's pricing rule, a replacement object (`PATCH /crm/pipelines/{slug}`, `pricing`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PricingRule {
    /// `stripe` or `manual`.
    pub mode: PricingMode,
    /// The counted field; absent means no deal gets a quantity from a field.
    #[serde(default)]
    pub counted_field: Option<CountedField>,
    /// The unit, singular ("seat").
    pub unit_label: String,
    /// The unit, plural ("seats").
    pub unit_label_plural: String,
    /// Whether one-time prices are offered.
    #[serde(default)]
    pub include_one_time: bool,
    /// The offered products and prices.
    #[serde(default)]
    pub offer: Vec<PricingOffer>,
    /// Win probability in percent by open stage key; a stage left out keeps its value.
    #[serde(default)]
    pub stage_probabilities: BTreeMap<String, i32>,
}

impl Default for PricingRule {
    fn default() -> Self {
        Self {
            mode: PricingMode::Manual,
            counted_field: None,
            unit_label: "unit".to_owned(),
            unit_label_plural: "units".to_owned(),
            include_one_time: false,
            offer: Vec::new(),
            stage_probabilities: BTreeMap::new(),
        }
    }
}

/// One tier of a tiered Stripe price; amounts are decimal strings in minor units.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PriceTierView {
    /// Upper bound of the tier; none for the last tier.
    pub up_to: Option<i64>,
    /// Price of one unit in the tier.
    pub unit_amount_decimal: Option<String>,
    /// Flat fee of the tier.
    pub flat_amount_decimal: Option<String>,
}

/// A Stripe `transform_quantity`: the quantity is divided and rounded before pricing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PriceTransformView {
    /// The divisor.
    pub divide_by: i64,
    /// `up` or `down`.
    pub round: String,
}

/// The Stripe price a deal carries: the snapshot its value is evaluated from (ADR-0111).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DealPriceView {
    /// The Stripe price id.
    pub price_id: String,
    /// The Stripe product id.
    pub product_id: String,
    /// The product name.
    pub product_name: String,
    /// The price nickname.
    pub nickname: Option<String>,
    /// The currency the amounts are in.
    pub currency: String,
    /// `per_unit` or `tiered`.
    pub billing_scheme: String,
    /// `graduated` or `volume` for a tiered price.
    pub tiers_mode: Option<String>,
    /// Price of one unit, a decimal string in minor units.
    pub unit_amount_decimal: Option<String>,
    /// The tiers of a tiered price, ordered by `up_to`; empty for a per-unit price.
    #[serde(default)]
    pub tiers: Vec<PriceTierView>,
    /// The quantity transform (divide and round) applied before pricing, when the price has one.
    #[serde(default)]
    pub transform_quantity: Option<PriceTransformView>,
    /// `day`, `week`, `month` or `year` for a recurring price.
    pub interval: Option<String>,
    /// Intervals between bills.
    pub interval_count: Option<i64>,
    /// `recurring` or `one_time`.
    pub price_type: String,
    /// Whether the price counts one unit.
    pub quantity_one: bool,
    /// False once the price is archived in Stripe; the deal keeps its value.
    pub active_in_stripe: bool,
    /// When the snapshot was taken or last refreshed.
    pub snapshotted_at: Timestamp,
}

/// A custom field definition (`GET /crm/fields`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CustomFieldDefinition {
    /// The entity the field belongs to.
    pub entity: FieldEntity,
    /// The key in the entity's `custom` object.
    pub key: String,
    /// The display label.
    pub label: String,
    /// The stored type (`text`, `number`, `date`, `select`, `multi_select`, `user`, `ref`, `url`, `checkbox`).
    #[serde(rename = "type")]
    #[schema(rename = "type")]
    pub field_type: String,
    /// Type-specific options, as interpreted by `wrapt-core::fields`.
    pub options: Value,
    /// Whether a value is required.
    pub required: bool,
    /// Display order.
    pub position: i64,
}

/// The next action of a deal as the viewer may see it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct NextAction {
    /// The task's key.
    pub task_key: String,
    /// The kind.
    pub kind: NextActionKind,
    /// The due date.
    pub due: Option<Date>,
    /// A suggested task shows as suggested and does not count for hygiene.
    pub suggested: bool,
}

/// A deal in a company's deal list (open first, then closed by `closed_at` descending).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DealSummary {
    /// The id.
    pub id: DealId,
    /// The key, `D-n`.
    pub key: String,
    /// The status.
    pub status: DealStatus,
    /// The stage key.
    pub stage: String,
    /// The stage name.
    pub stage_name: String,
    /// The stage kind.
    pub stage_kind: StageKind,
    /// The owner.
    pub owner_id: Option<UserId>,
    /// The value in minor units.
    pub value_cents: Option<i64>,
    /// The one-time amount in minor units, when the deal has one.
    #[serde(default)]
    pub value_one_time_cents: Option<i64>,
    /// The weighted monthly value of an open deal; none for a closed deal or a deal without a value.
    #[serde(default)]
    pub weighted_value_cents: Option<i64>,
    /// When the deal entered its stage.
    pub stage_entered_at: Timestamp,
    /// When it was closed.
    pub closed_at: Option<Timestamp>,
    /// The lost reason.
    pub lost_reason: Option<String>,
}

/// A deal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Deal {
    /// The id.
    pub id: DealId,
    /// The key, `D-n`.
    pub key: String,
    /// Canonical reference, equal to the key.
    #[serde(rename = "ref")]
    #[schema(rename = "ref")]
    pub reference: String,
    /// Number in the key.
    pub number: i64,
    /// Optimistic-concurrency version.
    pub version: Version,
    /// Creation instant.
    pub created_at: Timestamp,
    /// Last row change.
    pub updated_at: Timestamp,
    /// Creation attribution.
    pub created_by: Attribution,
    /// Last change attribution.
    pub updated_by: Attribution,
    /// Trash instant.
    pub deleted_at: Option<Timestamp>,
    /// Canonical application path, `/crm/deals/D-n`.
    pub url: String,
    /// The company.
    pub company: EntityRef,
    /// The company's status; a hidden company drops its deal from the board.
    pub company_status: CompanyStatus,
    /// The pipeline slug.
    pub pipeline: String,
    /// The stage key.
    pub stage: String,
    /// The stage name.
    pub stage_name: String,
    /// The stage kind.
    pub stage_kind: StageKind,
    /// Fractional order within the stage column.
    pub rank: String,
    /// The status.
    pub status: DealStatus,
    /// The owner.
    pub owner_id: Option<UserId>,
    /// The source text.
    pub source: Option<String>,
    /// The monthly value in minor units (MRR); none for a one-time deal.
    pub value_cents: Option<i64>,
    /// Whether the value was set by hand rather than by the pipeline rule.
    pub value_is_manual: bool,
    /// The one-time amount in minor units of a deal with a one-time price or a typed one-time
    /// amount; never added to MRR.
    #[serde(default)]
    pub value_one_time_cents: Option<i64>,
    /// What the rule gives now (monthly), whether or not the deal overrides it.
    #[serde(default)]
    pub computed_value_cents: Option<i64>,
    /// What the rule gives now (one-time).
    #[serde(default)]
    pub computed_one_time_cents: Option<i64>,
    /// True when a priced deal's value is typed over the computed one ("Overridden").
    #[serde(default)]
    pub value_overridden: bool,
    /// The quantity typed on the deal; absent uses the counted field (or 1 for a plan).
    #[serde(default)]
    pub quantity: Option<i64>,
    /// The Stripe price snapshot, when the deal has one.
    #[serde(default)]
    pub price: Option<DealPriceView>,
    /// The quantity the value was evaluated at: one for a plan, else the typed quantity, else the
    /// counted field. Absent when it is unknown or the pipeline is manual.
    #[serde(default)]
    pub effective_quantity: Option<i64>,
    /// What Stripe bills per interval (or once) at that quantity, in minor units, before it is
    /// normalised to a monthly value. Absent without a price snapshot.
    #[serde(default)]
    pub billed_cents: Option<i64>,
    /// The weighted monthly value (value times the stage's win probability, half up); only for an
    /// open deal with a monthly value.
    #[serde(default)]
    pub weighted_value_cents: Option<i64>,
    /// The current next action, if the viewer may read its task.
    pub next_action: Option<NextAction>,
    /// When the deal entered its stage.
    pub stage_entered_at: Timestamp,
    /// When it was closed.
    pub closed_at: Option<Timestamp>,
    /// The lost reason.
    pub lost_reason: Option<String>,
    /// Custom values.
    pub custom: Map<String, Value>,
    /// Provenance of the deal's fields, keyed by `stage`, `owner_id`, `source`, `status` and `custom.<key>`.
    pub fields: BTreeMap<String, FieldValue>,
    /// Set when the request named a merged key: the key that was asked for (`C-12`). The
    /// body is the survivor's (ADR-0008, CC6 D9).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirected_from: Option<String>,
}

/// A board card.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct DealCard {
    /// The deal id.
    pub id: DealId,
    /// The deal key, `D-n`.
    pub deal: String,
    /// The deal status; closed cards open the drawer with the deal selected.
    pub status: DealStatus,
    /// The stage key.
    pub stage: String,
    /// When a won or lost deal was closed; closed columns order by it, newest first.
    pub closed_at: Option<Timestamp>,
    /// Optimistic-concurrency version of the deal.
    pub version: Version,
    /// Fractional order within the column.
    pub rank: String,
    /// The company key, `C-n`.
    pub company: String,
    /// The company name.
    pub company_name: String,
    /// The deal owner.
    pub owner_id: Option<UserId>,
    /// The company's seat count; absent shows as "Size unknown".
    pub seats: Option<i64>,
    /// The value in minor units.
    pub value_cents: Option<i64>,
    /// The one-time amount in minor units, when the deal has one.
    #[serde(default)]
    pub value_one_time_cents: Option<i64>,
    /// What the pipeline rule gives now (monthly), whether or not the deal overrides it.
    #[serde(default)]
    pub computed_value_cents: Option<i64>,
    /// What the pipeline rule gives now (one-time).
    #[serde(default)]
    pub computed_one_time_cents: Option<i64>,
    /// True when a priced deal's value is typed over the computed one.
    #[serde(default)]
    pub value_overridden: bool,
    /// The quantity typed on the deal; absent uses the counted field (or 1 for a plan).
    #[serde(default)]
    pub quantity: Option<i64>,
    /// The Stripe price snapshot, when the deal has one.
    #[serde(default)]
    pub price: Option<DealPriceView>,
    /// The quantity the value was evaluated at: one for a plan, else the typed quantity, else the
    /// counted field. Absent when it is unknown or the pipeline is manual.
    #[serde(default)]
    pub effective_quantity: Option<i64>,
    /// What Stripe bills per interval (or once) at that quantity, in minor units, before it is
    /// normalised to a monthly value. Absent without a price snapshot.
    #[serde(default)]
    pub billed_cents: Option<i64>,
    /// The weighted monthly value of an open deal with a monthly value; none otherwise.
    #[serde(default)]
    pub weighted_value_cents: Option<i64>,
    /// What the company wants to use the product for.
    pub use_cases: Vec<String>,
    /// The next action, if the viewer may read its task.
    pub next_action: Option<NextAction>,
    /// The company is an existing customer (the "Existing customer" checkbox).
    #[serde(default)]
    pub existing_customer: bool,
    /// The badge text of an existing customer, for example `Customer`; absent when the company
    /// is not flagged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub customer_badge: Option<String>,
    /// When the deal entered its stage.
    pub stage_entered_at: Timestamp,
    /// The lost reason, on Lost cards.
    pub lost_reason: Option<String>,
    /// Meetings readable by the viewer.
    pub meeting_count: u32,
    /// Tasks readable by the viewer.
    pub task_count: u32,
    /// The newest unacknowledged signal the viewer may read (CC5 D8).
    pub signal: Option<crate::SignalLine>,
    /// MRR of a paying company, for holders of `dc:revenue` only (CC5 D8).
    pub revenue: Option<crate::RevenueLine>,
}

/// One stage column of the board.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct BoardColumn {
    /// The stage key.
    pub key: String,
    /// The stage name.
    pub name: String,
    /// The stage kind.
    pub kind: StageKind,
    /// Cards in the column that match the filter.
    pub count: u64,
    /// The summed value in minor units (none on Lost).
    pub value_cents: i64,
    /// The summed monthly value (MRR) of the column, in minor units (none on Lost). Equals
    /// `value_cents`, which stays for older readers.
    #[serde(default)]
    pub total_cents: i64,
    /// The weighted monthly value: open stages sum each deal's value times the stage's win
    /// probability (half up per deal), a won column counts in full, a lost one is 0.
    #[serde(default)]
    pub weighted_cents: i64,
    /// The summed one-time amounts of the column (none on Lost); never added to the monthly total.
    #[serde(default)]
    pub one_time_cents: i64,
    /// Cards with neither a monthly nor a one-time value (it counts as "without a value").
    #[serde(default)]
    pub without_value: u64,
    /// The first page of cards.
    pub cards: Vec<DealCard>,
    /// Continuation for `GET /crm/pipelines/{slug}/board/stages/{key}`, opaque and bound to the stage and filter.
    pub next_cursor: Option<String>,
}

/// The board of one pipeline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Board {
    /// The pipeline.
    pub pipeline: Pipeline,
    /// One column per stage in position order.
    pub stages: Vec<BoardColumn>,
}

/// The numbers of one stage of a pipeline, without its cards.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct StageSummary {
    /// The stage key.
    pub key: String,
    /// The stage kind.
    pub kind: StageKind,
    /// Deals in the stage that the viewer can read.
    pub count: u64,
    /// The summed value in minor units (none on Lost), as on the board column.
    pub value_cents: i64,
    /// As the board column: the monthly total.
    #[serde(default)]
    pub total_cents: i64,
    /// As the board column: the weighted monthly value.
    #[serde(default)]
    pub weighted_cents: i64,
    /// As the board column: the one-time total.
    #[serde(default)]
    pub one_time_cents: i64,
    /// As the board column: deals with no value.
    #[serde(default)]
    pub without_value: u64,
}

/// The per-stage counts and values of one pipeline: the board's column headers without the cards.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PipelineSummary {
    /// The pipeline slug.
    pub pipeline: String,
    /// Open deals the viewer can read (the header line "N open deals").
    #[serde(default)]
    pub open_count: u64,
    /// The monthly total of the open stages.
    #[serde(default)]
    pub total_cents: i64,
    /// The weighted monthly total of the open stages.
    #[serde(default)]
    pub weighted_cents: i64,
    /// The one-time total of the open stages.
    #[serde(default)]
    pub one_time_cents: i64,
    /// Open deals with no value.
    #[serde(default)]
    pub without_value: u64,
    /// One entry per stage in position order.
    pub stages: Vec<StageSummary>,
}

/// An email of a person; the address is masked for a viewer without `dc:crm.pii`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PersonEmail {
    /// The address, or `j•••@domain` when masked.
    pub email: String,
    /// The primary address.
    pub primary: bool,
}

/// A person's link to a company, seen from the company.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Contact {
    /// The person.
    pub person: EntityRef,
    /// The id of the person.
    pub person_id: PersonId,
    /// The role at the company.
    pub title: Option<String>,
    /// The primary contact of the company.
    pub is_primary_contact: bool,
    /// Whether the person still works there.
    pub is_current: bool,
    /// The person's emails.
    pub emails: Vec<PersonEmail>,
    /// The phone, masked to its last two digits without the class.
    pub phone: Option<String>,
    /// The LinkedIn URL; null without the class.
    pub linkedin_url: Option<String>,
    /// True when emails, phone or LinkedIn were masked for this viewer.
    pub pii_masked: bool,
    /// The last meeting the viewer may know of.
    pub last_meeting_at: Option<Timestamp>,
}

/// A person's link to a company, seen from the person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Affiliation {
    /// The company.
    pub company: EntityRef,
    /// The role.
    pub title: Option<String>,
    /// The primary contact of the company.
    pub is_primary_contact: bool,
    /// Whether the person still works there.
    pub is_current: bool,
}

/// A person.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Person {
    /// The id.
    pub id: PersonId,
    /// The key, `P-n`.
    pub key: String,
    /// Canonical reference, equal to the key.
    #[serde(rename = "ref")]
    #[schema(rename = "ref")]
    pub reference: String,
    /// Number in the key.
    pub number: i64,
    /// Optimistic-concurrency version.
    pub version: Version,
    /// Creation instant.
    pub created_at: Timestamp,
    /// Last row change.
    pub updated_at: Timestamp,
    /// Creation attribution.
    pub created_by: Attribution,
    /// Last change attribution.
    pub updated_by: Attribution,
    /// Canonical application path, `/crm/people/P-n`.
    pub url: String,
    /// The full name; "Erased person" after erasure.
    pub full_name: Option<String>,
    /// The status.
    pub status: PersonStatus,
    /// How the person entered the CRM.
    pub origin: Origin,
    /// Emails, masked without the class.
    pub emails: Vec<PersonEmail>,
    /// The phone, masked to its last two digits without the class.
    pub phone: Option<String>,
    /// The LinkedIn URL; null without the class.
    pub linkedin_url: Option<String>,
    /// True when emails, phone or LinkedIn were masked for this viewer.
    pub pii_masked: bool,
    /// Companies, current first.
    pub companies: Vec<Affiliation>,
    /// The last meeting the viewer may know of.
    pub last_meeting_at: Option<Timestamp>,
    /// Custom values.
    pub custom: Map<String, Value>,
    /// Provenance of the person's fields.
    pub fields: BTreeMap<String, FieldValue>,
    /// Set when the request named a merged key: the key that was asked for (`C-12`). The
    /// body is the survivor's (ADR-0008, CC6 D9).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirected_from: Option<String>,
}

/// A row of the people list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PersonRow {
    /// The id.
    pub id: PersonId,
    /// The key.
    pub key: String,
    /// The full name.
    pub full_name: Option<String>,
    /// The role at the primary company.
    pub title: Option<String>,
    /// The primary company.
    pub company: Option<EntityRef>,
    /// The status.
    pub status: PersonStatus,
    /// The last meeting the viewer may know of.
    pub last_meeting_at: Option<Timestamp>,
    /// Creation instant.
    pub created_at: Timestamp,
    /// True when emails were masked for this viewer.
    pub pii_masked: bool,
    /// The primary email, masked like the person's for a viewer without `dc:crm.pii`.
    pub email: Option<String>,
}

/// Counts and dates kept per company (ADR-0081, MVP columns).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CompanySummary {
    /// The latest timeline item the viewer may read.
    pub last_activity_at: Option<Timestamp>,
    /// The latest held meeting.
    pub last_meeting_at: Option<Timestamp>,
    /// The next scheduled meeting.
    pub next_meeting_at: Option<Timestamp>,
    /// Page views of the last seven days (web analytics).
    #[serde(default)]
    pub web_views_7d: Option<u32>,
    /// People seen on the web over the last seven days (the sum of the daily counts).
    #[serde(default)]
    pub web_people_7d: Option<u32>,
    /// Weekly active users over the company's linked product accounts.
    #[serde(default)]
    pub product_active_users_7d: Option<u32>,
    /// The worst health over the linked product accounts.
    #[serde(default)]
    pub product_health: Option<ProductHealth>,
    /// MRR in minor units in `mrr_currency`; only for holders of `dc:revenue`.
    #[serde(default)]
    pub mrr_cents: Option<i64>,
    /// The currency of the revenue columns; only for holders of `dc:revenue`.
    #[serde(default)]
    pub mrr_currency: Option<String>,
    /// Paid seats; only for holders of `dc:revenue`.
    #[serde(default)]
    pub seats: Option<u32>,
    /// The plan; only for holders of `dc:revenue`.
    #[serde(default)]
    pub plan: Option<String>,
    /// The billing status; only for holders of `dc:revenue`.
    #[serde(default)]
    pub billing_status: Option<BillingStatus>,
    /// Since when the company pays; only for holders of `dc:revenue`.
    #[serde(default)]
    pub paying_since: Option<Date>,
    /// The labels of the revenue sources the company pays (for example `Acme`).
    #[serde(default)]
    pub customer_of: Vec<String>,
}

/// A company.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Company {
    /// The id.
    pub id: CompanyId,
    /// The key, `C-n`.
    pub key: String,
    /// Canonical reference, equal to the key.
    #[serde(rename = "ref")]
    #[schema(rename = "ref")]
    pub reference: String,
    /// Number in the key.
    pub number: i64,
    /// Optimistic-concurrency version.
    pub version: Version,
    /// Creation instant.
    pub created_at: Timestamp,
    /// Last row change.
    pub updated_at: Timestamp,
    /// Creation attribution.
    pub created_by: Attribution,
    /// Last change attribution.
    pub updated_by: Attribution,
    /// Trash instant.
    pub deleted_at: Option<Timestamp>,
    /// Canonical application path, `/crm/companies/C-n`.
    pub url: String,
    /// The name, 1 to 200 characters.
    pub name: String,
    /// The status.
    pub status: CompanyStatus,
    /// The account owner.
    pub owner_id: Option<UserId>,
    /// The website.
    pub website: Option<String>,
    /// The source text.
    pub source: Option<String>,
    /// How the company entered the CRM.
    pub origin: Origin,
    /// The effective relationship: the hand-set value, else `prospect` while a deal is open, else null.
    pub relationship: Option<Relationship>,
    /// Custom values.
    pub custom: Map<String, Value>,
    /// Provenance of the company's fields, keyed by core field name or `custom.<key>`.
    pub fields: BTreeMap<String, FieldValue>,
    /// The company's domains.
    pub domains: Vec<Domain>,
    /// The open deal, if any.
    pub deal: Option<Deal>,
    /// Every live deal of the company, open first, then closed by `closed_at` descending.
    pub deals: Vec<DealSummary>,
    /// Contacts, primary first.
    pub contacts: Vec<Contact>,
    /// Dates kept per company.
    pub summary: Option<CompanySummary>,
    /// The product accounts linked to the company (CC5 D10), with the account's name.
    #[serde(default)]
    pub accounts: Vec<crate::AccountLink>,
    /// True when any contact detail was masked for this viewer.
    pub pii_masked: bool,
    /// Set when the request named a merged key: the key that was asked for (`C-12`). The
    /// body is the survivor's (ADR-0008, CC6 D9).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirected_from: Option<String>,
}

/// A row of the companies list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CompanyRow {
    /// The id.
    pub id: CompanyId,
    /// The key.
    pub key: String,
    /// The name.
    pub name: String,
    /// The status.
    pub status: CompanyStatus,
    /// The account owner.
    pub owner_id: Option<UserId>,
    /// The effective relationship.
    pub relationship: Option<Relationship>,
    /// The primary domain.
    pub primary_domain: Option<String>,
    /// The open deal's key.
    pub deal: Option<String>,
    /// The open deal's stage key.
    pub stage: Option<String>,
    /// The open deal's value in cents.
    pub value_cents: Option<i64>,
    /// The open deal's one-time amount in cents.
    #[serde(default)]
    pub value_one_time_cents: Option<i64>,
    /// The open deal's weighted monthly value.
    #[serde(default)]
    pub weighted_value_cents: Option<i64>,
    /// The open deal's next action, when the viewer can read its task.
    pub next_action: Option<NextAction>,
    /// The latest closed deal's key, for a company without an open deal.
    pub closed_deal: Option<String>,
    /// The latest closed deal's stage key (`won` or `lost`).
    pub closed_stage: Option<String>,
    /// What the company wants to use the product for (its profile answer).
    pub use_cases: Vec<String>,
    /// The seat count.
    pub seats: Option<i64>,
    /// The latest activity the viewer may read.
    pub last_activity_at: Option<Timestamp>,
    /// The latest held meeting.
    pub last_meeting_at: Option<Timestamp>,
    /// The next scheduled meeting.
    pub next_meeting_at: Option<Timestamp>,
    /// Creation instant.
    pub created_at: Timestamp,
    /// Last row change.
    pub updated_at: Timestamp,
    /// New and total signals the viewer may read (CC5 D8).
    pub signals: crate::SignalCounts,
    /// MRR of a paying company, for holders of `dc:revenue` only (CC5 D8).
    pub revenue: Option<crate::RevenueLine>,
}

/// A named company list (`GET /companies/views`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CompanyView {
    /// The view key: `relevant`, `all` or `hidden`.
    pub key: String,
    /// The display name.
    pub name: String,
    /// Whether this is the default view.
    pub default: bool,
}

/// One item of a company timeline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct TimelineItem {
    /// The id.
    pub id: uuid::Uuid,
    /// The item kind, for example `crm.stage_changed`, `meeting.held`, `task.completed`, `note.attached`.
    pub kind: String,
    /// When it happened.
    pub occurred_at: Timestamp,
    /// The module that produced it.
    pub source_module: String,
    /// The source entity, for example `M-41` or `T-226`.
    pub subject_ref: Option<String>,
    /// The company key, for example `C-3`; it matters for reads across companies.
    pub company: String,
    /// The deal, if the item is about one.
    pub deal: Option<String>,
    /// The person, if the item is about one.
    pub person: Option<String>,
    /// A small versioned render payload; personal data in it is replaced by "External participant" after erasure.
    pub payload: Value,
    /// The line to show, rendered by the CRM for web, product, revenue, A/B and signal items
    /// (CC5 D4); absent for the older kinds, which the screens format themselves.
    #[serde(default)]
    pub text: Option<String>,
    /// A link to the provider's screen for the item.
    #[serde(default)]
    pub evidence: Option<Evidence>,
}

/// A page of the company timeline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct TimelinePage {
    /// Items the viewer may read, newest first.
    pub items: Vec<TimelineItem>,
    /// Items of the same kinds the viewer may not read.
    pub hidden_count: u64,
    /// Continuation, opaque.
    pub next_cursor: Option<String>,
}

/// A company the CRM suggests creating from an unknown business domain (U2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Suggestion {
    /// The registrable domain.
    pub domain: String,
    /// The name derived from the domain.
    pub derived_name: String,
    /// The state.
    pub state: SuggestionState,
    /// The meeting or run that first met the domain.
    pub first_caller_ref: Option<String>,
    /// When it was first met.
    pub created_at: Timestamp,
}

/// A hand-made matching decision that is never reverted automatically.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MatchOverride {
    /// The id.
    pub id: uuid::Uuid,
    /// What the override is about.
    pub subject_kind: SubjectKind,
    /// The email (masked without the class), domain or meeting key.
    pub subject_key: String,
    /// The company key; null means "not a customer call".
    pub target: Option<String>,
    /// Who made it.
    pub created_by: UserId,
    /// When.
    pub created_at: Timestamp,
}

/// One field whose values differ between the two sides of a merge (CC6 D10).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct MergeFieldDiff {
    /// The field key: a core field name or `custom.<key>`.
    pub key: String,
    /// The display label.
    pub label: String,
    /// The loser's value.
    pub loser_value: Value,
    /// The survivor's value.
    pub survivor_value: Value,
    /// The side the merge keeps when the request names no choice.
    pub default: crate::MergeSide,
}

/// An open deal on each side in the same pipeline; the request names the survivor (CC6 D6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DealConflict {
    /// The pipeline slug.
    pub pipeline: String,
    /// The loser company's open deal.
    pub loser_deal: DealSummary,
    /// The survivor company's open deal.
    pub survivor_deal: DealSummary,
}

/// How many rows a merge moves, by kind. A company merge fills `domains`, `contacts`, `deals`,
/// `accounts` and `timeline_items`; a person merge fills `emails`, `affiliations` and
/// `timeline_items`. Members that do not apply stay 0.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MergeMoves {
    /// Company: domains moved to the survivor.
    #[serde(default)]
    pub domains: u32,
    /// Company: contacts (affiliations) moved to the survivor.
    #[serde(default)]
    pub contacts: u32,
    /// Company: deals moved to the survivor.
    #[serde(default)]
    pub deals: u32,
    /// Company: product accounts moved to the survivor.
    #[serde(default)]
    pub accounts: u32,
    /// Person: emails moved to the survivor.
    #[serde(default)]
    pub emails: u32,
    /// Person: company affiliations moved to the survivor.
    #[serde(default)]
    pub affiliations: u32,
    /// Timeline items moved to the survivor.
    #[serde(default)]
    pub timeline_items: u32,
}

/// Why a merge is refused (CC6 D2), shown before submit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MergeBlocked {
    /// A stable machine code, for example `already_merged`.
    pub code: String,
    /// The reason in words.
    pub message: String,
}

/// `GET /companies/{key}/merge-preview` and `GET /people/{key}/merge-preview` (CC6 D10).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct MergePreview {
    /// The loser.
    pub from: EntityRef,
    /// The survivor.
    pub into: EntityRef,
    /// Only the fields whose values differ.
    pub fields: Vec<MergeFieldDiff>,
    /// Open deals in the same pipeline on both sides (company merges only).
    pub deal_conflicts: Vec<DealConflict>,
    /// What moves.
    pub moves: MergeMoves,
    /// The refusal, when the merge would be refused.
    #[serde(default)]
    pub blocked: Option<MergeBlocked>,
}

/// What saving a pricing rule would change, over the deals the caller can read (the save itself
/// recomputes the whole pipeline).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PricingPreview {
    /// Open deals the caller can read.
    pub open: u64,
    /// Open deals whose value changes.
    pub changed: u64,
    /// Open deals that keep their value: overridden, typed, or kept over from a manual rule.
    pub kept: u64,
    /// Open deals whose price the new rule no longer offers; they keep it and their value.
    pub gone: u64,
    /// The monthly total of open deals now.
    pub old_total_cents: i64,
    /// The monthly total after saving.
    pub new_total_cents: i64,
    /// The weighted monthly total now.
    pub old_weighted_cents: i64,
    /// The weighted monthly total after saving.
    pub new_weighted_cents: i64,
    /// The one-time total now.
    pub old_one_time_cents: i64,
    /// The one-time total after saving.
    pub new_one_time_cents: i64,
}

/// Why a deal was not linked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct LinkSkipped {
    /// The deal key.
    pub deal: String,
    /// `not_found`, `already_priced`, `no_quantity` or `value_differs`.
    pub reason: String,
}

/// The outcome of `:linkDeals`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct LinkDealsResult {
    /// The deals linked (or that would be, on a dry run).
    pub linked: Vec<String>,
    /// The deals left alone, with the reason.
    pub skipped: Vec<LinkSkipped>,
}

/// The history hint of one open stage (ADR-0111, "The history hint"): what the pipeline's own
/// closed deals suggest as the stage's win probability. Counts only; never a deal name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct StageHint {
    /// The open stage key.
    pub stage: String,
    /// `round(100 x won / closed)`, a whole percent; null below `min_closed`.
    pub suggested_pct: Option<i32>,
    /// Deals that entered the stage in the window, are now closed and are readable by the caller.
    pub closed: u64,
    /// Of those, deals now won.
    pub won: u64,
    /// The sample a percent needs (20).
    pub min_closed: u32,
    /// The trailing window in months (12).
    pub window_months: u32,
}

/// `GET /crm/pipelines/{slug}/stage-hints`: one hint per open stage in board order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct StageHints {
    /// The pipeline slug.
    pub pipeline: String,
    /// One hint per open stage.
    pub items: Vec<StageHint>,
}
