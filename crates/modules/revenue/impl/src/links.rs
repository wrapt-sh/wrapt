//! The customer link store (plan DT7c D16, ADR-0075 sections 1 and 2): one current row per
//! `(source, Stripe customer)` with validity history, and the one function every writer uses to
//! change it. A change closes the old row (`valid_to`), inserts the new one, bumps the customer's
//! revision (the `as_of` of the C5 facts), enqueues the dictionary push and emits
//! `revenue.customer.mapped` (OR-3), all in the caller's transaction.

use serde_json::Value;
use sqlx::FromRow;
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_db::Tx;
use wrapt_revenue_api::{CustomerMappedV1, RevenueError};

use crate::RevenueDeps;
use crate::dict::{DictTable, enqueue_push};
use crate::events::emit;
use crate::ledger::bump_customer_revision;
use crate::service::unavailable;

/// How an account link was found, strongest first (ADR-0075 section 2). `user_email` is a
/// follow-up: it is a suggestion only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AccountMethod {
    /// A person set it.
    Manual,
    /// The product sent the Stripe customer as an account trait.
    ProductTrait,
    /// The customer's (or subscription's) metadata names the workspace.
    StripeMetadata,
    /// The `client_reference_id` of a completed checkout session.
    CheckoutReference,
}

impl AccountMethod {
    /// The stored value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::ProductTrait => "product_trait",
            Self::StripeMetadata => "stripe_metadata",
            Self::CheckoutReference => "checkout_reference",
        }
    }

    /// Parses the stored value; `user_email` (a follow-up) reads as the weakest method.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "manual" => Some(Self::Manual),
            "product_trait" => Some(Self::ProductTrait),
            "stripe_metadata" => Some(Self::StripeMetadata),
            "checkout_reference" | "user_email" => Some(Self::CheckoutReference),
            _ => None,
        }
    }

    /// ADR-0075 section 1: 1.0 / 1.0 / 1.0 / 0.9.
    #[must_use]
    pub const fn confidence(self) -> f64 {
        match self {
            Self::CheckoutReference => 0.9,
            _ => 1.0,
        }
    }
}

/// How a company link was found, strongest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CompanyMethod {
    /// A person set it, or accepted a suggestion.
    Manual,
    /// The account's company link in the CRM.
    AccountCompany,
    /// The CRM resolver matched a business domain.
    CrmResolverDomain,
}

impl CompanyMethod {
    /// The stored value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::AccountCompany => "account_company",
            Self::CrmResolverDomain => "crm_resolver_domain",
        }
    }

    /// Parses the stored value.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "manual" => Some(Self::Manual),
            "account_company" => Some(Self::AccountCompany),
            "crm_resolver_domain" => Some(Self::CrmResolverDomain),
            _ => None,
        }
    }
}

/// The account side of a link.
#[derive(Debug, Clone, PartialEq)]
pub struct AccountSide {
    /// `namespace:account_id`.
    pub account_ref: String,
    /// How it was found.
    pub method: AccountMethod,
    /// 0 to 1.
    pub confidence: f64,
}

/// The company side of a link.
#[derive(Debug, Clone, PartialEq)]
pub struct CompanySide {
    /// The CRM company id.
    pub id: Uuid,
    /// The key, `C-n`.
    pub key: String,
    /// How it was found.
    pub method: CompanyMethod,
    /// 0 to 1.
    pub confidence: f64,
}

/// A link's content (what a writer asks for), without its history columns.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LinkSides {
    /// The account, when known.
    pub account: Option<AccountSide>,
    /// The company, when known.
    pub company: Option<CompanySide>,
}

impl LinkSides {
    /// Whether nothing is linked.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.account.is_none() && self.company.is_none()
    }

    /// Whether `other` links the same account and company by the same methods (confidence follows
    /// the method).
    fn same_as(&self, other: &Self) -> bool {
        let account = |s: &Self| {
            s.account
                .as_ref()
                .map(|a| (a.account_ref.clone(), a.method))
        };
        let company = |s: &Self| s.company.as_ref().map(|c| (c.id, c.key.clone(), c.method));
        account(self) == account(other) && company(self) == company(other)
    }
}

/// The current row of a customer.
#[derive(Debug, Clone, FromRow)]
pub struct CurrentLink {
    /// Row id.
    pub id: Uuid,
    account_ref: Option<String>,
    account_method: Option<String>,
    account_confidence: Option<f64>,
    company_id: Option<Uuid>,
    company_key: Option<String>,
    company_method: Option<String>,
    company_confidence: Option<f64>,
}

impl CurrentLink {
    /// The content of the row.
    #[must_use]
    pub fn sides(&self) -> LinkSides {
        let account = match (&self.account_ref, self.account_method.as_deref()) {
            (Some(account_ref), Some(m)) => AccountMethod::parse(m).map(|method| AccountSide {
                account_ref: account_ref.clone(),
                method,
                confidence: self
                    .account_confidence
                    .unwrap_or_else(|| method.confidence()),
            }),
            _ => None,
        };
        let company = match (
            self.company_id,
            &self.company_key,
            self.company_method.as_deref(),
        ) {
            (Some(id), Some(key), Some(m)) => CompanyMethod::parse(m).map(|method| CompanySide {
                id,
                key: key.clone(),
                method,
                confidence: self.company_confidence.unwrap_or(1.0),
            }),
            _ => None,
        };
        LinkSides { account, company }
    }
}

/// The source of a link in the caller's terms.
#[derive(Debug, Clone)]
pub struct LinkSource {
    /// Row id.
    pub id: Uuid,
    /// The key (`quince`, `toucan`): the public, project-local name.
    pub key: String,
    /// The immutable warehouse identity (ADR-0112 "PJ8h notes"): ClickHouse `source_id`.
    pub warehouse_id: String,
}

/// Who wrote a link and why.
#[derive(Debug, Clone)]
pub struct Provenance {
    /// The person, when one acted.
    pub created_by: Option<Uuid>,
    /// `system`, `manual`, `suggestion` or `crm_merge`.
    pub via: &'static str,
    /// What the decision rested on.
    pub evidence: Value,
}

/// The current row of `(source, customer)`, locked for update.
///
/// # Errors
/// [`RevenueError::Unavailable`] when the database fails.
pub async fn current_link(
    tx: &mut Tx,
    source_id: Uuid,
    customer: &str,
    lock: bool,
) -> Result<Option<CurrentLink>, RevenueError> {
    let sql = if lock {
        "SELECT id, account_ref, account_method, account_confidence::float8 AS account_confidence,
                company_id, company_key, company_method, company_confidence::float8 AS company_confidence
         FROM revenue.customer_link WHERE source_id = $1 AND stripe_customer_id = $2 AND valid_to IS NULL FOR UPDATE"
    } else {
        "SELECT id, account_ref, account_method, account_confidence::float8 AS account_confidence,
                company_id, company_key, company_method, company_confidence::float8 AS company_confidence
         FROM revenue.customer_link WHERE source_id = $1 AND stripe_customer_id = $2 AND valid_to IS NULL"
    };
    sqlx::query_as(sql)
        .bind(source_id)
        .bind(customer)
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)
}

/// Serialises writers of one customer's link (the unique index alone cannot protect a first
/// insert from a concurrent first insert).
///
/// # Errors
/// [`RevenueError::Unavailable`] when the database fails.
pub async fn lock_customer(
    tx: &mut Tx,
    source_id: Uuid,
    customer: &str,
) -> Result<(), RevenueError> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
        .bind(format!("revenue.link:{source_id}:{customer}"))
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
    Ok(())
}

/// Replaces the current link of a customer with `new`, when it differs: closes the old row,
/// inserts the new one (none when `new` is empty), bumps the customer's revision, enqueues the
/// dictionary push, moves the customer's identifier in the Directory and emits
/// `revenue.customer.mapped`. The caller holds [`lock_customer`].
/// Returns the revision of the change, or `None` when nothing changed.
///
/// # Errors
/// [`RevenueError::Unavailable`] when the database or the event write fails.
pub async fn replace_link(
    deps: &RevenueDeps,
    tx: &mut Tx,
    source: &LinkSource,
    customer: &str,
    new: &LinkSides,
    provenance: &Provenance,
) -> Result<Option<Timestamp>, RevenueError> {
    let old = current_link(tx, source.id, customer, true).await?;
    let old_sides = old.as_ref().map(CurrentLink::sides).unwrap_or_default();
    if old_sides.same_as(new) {
        return Ok(None);
    }
    let now = deps.clock.now();
    let mut row_id = old.as_ref().map_or_else(Uuid::now_v7, |o| o.id);
    if let Some(old) = &old {
        sqlx::query(
            "UPDATE revenue.customer_link SET valid_to = GREATEST($2, valid_from) WHERE id = $1",
        )
        .bind(old.id)
        .bind(now)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
    }
    if !new.is_empty() {
        row_id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO revenue.customer_link
               (id, source_id, stripe_customer_id, account_ref, account_method, account_confidence,
                company_id, company_key, company_method, company_confidence,
                valid_from, created_by, created_via, evidence)
             VALUES ($1, $2, $3, $4, $5, $6::float8::numeric, $7, $8, $9, $10::float8::numeric, $11, $12, $13, $14)",
        )
        .bind(row_id)
        .bind(source.id)
        .bind(customer)
        .bind(new.account.as_ref().map(|a| a.account_ref.clone()))
        .bind(new.account.as_ref().map(|a| a.method.as_str()))
        .bind(new.account.as_ref().map(|a| a.confidence))
        .bind(new.company.as_ref().map(|c| c.id))
        .bind(new.company.as_ref().map(|c| c.key.clone()))
        .bind(new.company.as_ref().map(|c| c.method.as_str()))
        .bind(new.company.as_ref().map(|c| c.confidence))
        .bind(now)
        .bind(provenance.created_by)
        .bind(provenance.via)
        .bind(&provenance.evidence)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
    }
    let revision = bump_customer_revision(tx, source.id, customer, now).await?;
    enqueue_push(deps, tx, DictTable::CustomerLinks).await?;
    crate::identifiers::follow(
        deps,
        tx,
        &source.key,
        customer,
        old_sides.company.as_ref(),
        new.company.as_ref(),
    )
    .await?;
    emit(
        &deps.events,
        tx,
        "revenue.customer.mapped",
        "customer",
        &format!("{}-{customer}", source.warehouse_id),
        row_id,
        &CustomerMappedV1 {
            source_id: source.id,
            stripe_customer_id: customer.to_owned(),
            old_account_ref: old_sides.account.as_ref().map(|a| a.account_ref.clone()),
            new_account_ref: new.account.as_ref().map(|a| a.account_ref.clone()),
            old_company_ref: old_sides.company.as_ref().map(|c| c.id.to_string()),
            new_company_ref: new.company.as_ref().map(|c| c.id.to_string()),
            account_method: new.account.as_ref().map(|a| a.method.as_str().to_owned()),
            company_method: new.company.as_ref().map(|c| c.method.as_str().to_owned()),
            revision_at: revision,
        },
    )
    .await?;
    Ok(Some(revision))
}

/// What erasing a customer's mapping removed.
#[derive(Debug, Default, Clone, Copy)]
pub struct Erased {
    /// Link rows deleted (history included).
    pub links: u64,
    /// Suggestions deleted.
    pub suggestions: u64,
}

/// Privacy (D9): announces the open link as removed (`revenue.customer.mapped` with nulls, a newer
/// revision), then deletes the customer's link history and queue items, and enqueues the
/// dictionary push that writes `is_deleted` for it.
///
/// # Errors
/// [`RevenueError::Unavailable`] when the database or the event write fails.
pub async fn erase_customer(
    deps: &RevenueDeps,
    tx: &mut Tx,
    source: &LinkSource,
    customer: &str,
) -> Result<Erased, RevenueError> {
    lock_customer(tx, source.id, customer).await?;
    replace_link(
        deps,
        tx,
        source,
        customer,
        &LinkSides::default(),
        &Provenance {
            created_by: None,
            via: "system",
            evidence: serde_json::json!({"reason": "erasure"}),
        },
    )
    .await?;
    crate::identifiers::forget(deps, tx, &source.key, customer).await?;
    let links = sqlx::query(
        "DELETE FROM revenue.customer_link WHERE source_id = $1 AND stripe_customer_id = $2",
    )
    .bind(source.id)
    .bind(customer)
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?
    .rows_affected();
    let suggestions = sqlx::query(
        "DELETE FROM revenue.link_suggestion WHERE source_id = $1 AND stripe_customer_id = $2",
    )
    .bind(source.id)
    .bind(customer)
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?
    .rows_affected();
    if links > 0 {
        enqueue_push(deps, tx, DictTable::CustomerLinks).await?;
    }
    Ok(Erased { links, suggestions })
}
