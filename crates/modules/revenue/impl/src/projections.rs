//! The mapping signals Revenue keeps for itself (plan DT7c D16, task H1): `account_trait` from
//! `product.account.created|updated` (ADR-0062 delivers the Stripe customer and the billing source
//! as events, not by letting Revenue read the analytics tables) and `account_company` from
//! `crm.company_account.linked|unlinked`. The CRM's domain events only trigger a mapping run.
//!
//! Every handler runs in one transaction with its dedupe row, updates the projection and enqueues
//! the mapping runs the change calls for (`revenue.map_customers`, coalesced by scope). Like the
//! other consumers that must not lose events it ignores the `revenue.enabled` gate; the job holds
//! the gate.

use std::sync::Arc;

use futures_core::future::BoxFuture;
use uuid::Uuid;
use wrapt_analytics_api::events::{
    ACCOUNT_CREATED, ACCOUNT_UPDATED, AccountCreatedV1, AccountFacts, AccountUpdatedV1,
};
use wrapt_crm_api::{CompanyAccountLinkedV1, CompanyAccountUnlinkedV1};
use wrapt_db::Tx;
use wrapt_events::{ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError};

use crate::consumer::LateRevenue;
use crate::mapping::{MapArgs, enqueue_map};
use crate::service::unavailable;
use crate::{RevenueDeps, SCHEMA};

/// The consumer's name, as listed in the composition pins and `processed_event`.
pub const PROJECTIONS_CONSUMER: &str = "revenue.projections";

const LINKED: &str = "crm.company_account.linked";
const UNLINKED: &str = "crm.company_account.unlinked";
const DOMAIN_ADDED: &str = "crm.company.domain_added";
const DOMAIN_REMOVED: &str = "crm.company.domain_removed";

/// The projection consumer over the late-bound dependencies.
#[must_use]
pub fn projections_consumer(late: LateRevenue) -> ConsumerSpec {
    ConsumerSpec::new(
        PROJECTIONS_CONSUMER,
        EventFilter::Types(vec![
            ACCOUNT_CREATED,
            ACCOUNT_UPDATED,
            LINKED,
            UNLINKED,
            DOMAIN_ADDED,
            DOMAIN_REMOVED,
        ]),
        Arc::new(Projections(late)),
    )
}

struct Projections(LateRevenue);

fn retryable<T: std::fmt::Debug>(failure: T) -> HandlerError {
    tracing::warn!(?failure, "a revenue projection attempt failed");
    HandlerError::retryable("the revenue store is unavailable")
}

fn invalid<T>(_: T) -> HandlerError {
    HandlerError::permanent("the event payload does not decode")
}

impl EventHandler for Projections {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if !event.known {
                return Err(HandlerError::unsupported("the event version is unknown"));
            }
            let deps = self
                .0
                .get()
                .ok_or_else(|| HandlerError::retryable("revenue is not wired yet"))?;
            let mut tx = Tx::begin(cx.db(), SCHEMA, cx.ctx())
                .await
                .map_err(retryable)?;
            if !crate::fence::dedupe(&mut tx, cx.consumer(), event.id)
                .await
                .map_err(retryable)?
            {
                tx.commit().await.map_err(retryable)?;
                return Ok(());
            }
            match event.event_type.as_str() {
                ACCOUNT_CREATED => {
                    let p: AccountCreatedV1 =
                        serde_json::from_value(event.payload.clone()).map_err(invalid)?;
                    trait_changed(deps, &mut tx, &p.account)
                        .await
                        .map_err(retryable)?;
                }
                ACCOUNT_UPDATED => {
                    let p: AccountUpdatedV1 =
                        serde_json::from_value(event.payload.clone()).map_err(invalid)?;
                    trait_changed(deps, &mut tx, &p.account)
                        .await
                        .map_err(retryable)?;
                }
                LINKED => {
                    let p: CompanyAccountLinkedV1 =
                        serde_json::from_value(event.payload.clone()).map_err(invalid)?;
                    linked(deps, &mut tx, event.subject.id, &p)
                        .await
                        .map_err(retryable)?;
                }
                UNLINKED => {
                    let p: CompanyAccountUnlinkedV1 =
                        serde_json::from_value(event.payload.clone()).map_err(invalid)?;
                    unlinked(deps, &mut tx, event.subject.id, &p)
                        .await
                        .map_err(retryable)?;
                }
                DOMAIN_ADDED | DOMAIN_REMOVED => {
                    // A company's domains changed: any customer's resolver answer may change.
                    enqueue_map(deps, &mut tx, &MapArgs::default())
                        .await
                        .map_err(retryable)?;
                }
                _ => {}
            }
            tx.commit().await.map_err(retryable)?;
            Ok(())
        })
    }
}

fn blank(value: &Option<String>) -> Option<String> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
}

/// Stores the account's traits and asks for the mapping of the customer it named and of the one it
/// named before.
async fn trait_changed(
    deps: &RevenueDeps,
    tx: &mut Tx,
    facts: &AccountFacts,
) -> Result<(), wrapt_revenue_api::RevenueError> {
    let customer = blank(&facts.stripe_customer_id);
    let billing = blank(&facts.billing_source);
    let before: Option<(Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT stripe_customer_id, billing_source FROM revenue.account_trait
         WHERE namespace = $1 AND account_id = $2 FOR UPDATE",
    )
    .bind(&facts.namespace)
    .bind(&facts.account_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    if before.as_ref() == Some(&(customer.clone(), billing.clone())) {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO revenue.account_trait (namespace, account_id, stripe_customer_id, billing_source, updated_at)
         VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (namespace, account_id) DO UPDATE
           SET stripe_customer_id = EXCLUDED.stripe_customer_id,
               billing_source = EXCLUDED.billing_source,
               updated_at = EXCLUDED.updated_at",
    )
    .bind(&facts.namespace)
    .bind(&facts.account_id)
    .bind(&customer)
    .bind(&billing)
    .bind(deps.clock.now())
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?;
    let mut touched = vec![];
    touched.extend(before.and_then(|b| b.0));
    touched.extend(customer);
    touched.sort();
    touched.dedup();
    for id in touched {
        enqueue_map(
            deps,
            tx,
            &MapArgs {
                source_id: None,
                customer: Some(id),
            },
        )
        .await?;
    }
    Ok(())
}

async fn linked(
    deps: &RevenueDeps,
    tx: &mut Tx,
    company_id: Uuid,
    p: &CompanyAccountLinkedV1,
) -> Result<(), wrapt_revenue_api::RevenueError> {
    sqlx::query(
        "INSERT INTO revenue.account_company (account_ref, company_id, company_key, updated_at)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (account_ref) DO UPDATE
           SET company_id = EXCLUDED.company_id, company_key = EXCLUDED.company_key,
               updated_at = EXCLUDED.updated_at",
    )
    .bind(&p.account_ref)
    .bind(company_id)
    .bind(&p.company)
    .bind(deps.clock.now())
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?;
    remap_customers_of(deps, tx, &p.account_ref).await
}

async fn unlinked(
    deps: &RevenueDeps,
    tx: &mut Tx,
    company_id: Uuid,
    p: &CompanyAccountUnlinkedV1,
) -> Result<(), wrapt_revenue_api::RevenueError> {
    // A later link to another company stays: only the unlinked company's row goes.
    sqlx::query("DELETE FROM revenue.account_company WHERE account_ref = $1 AND company_id = $2")
        .bind(&p.account_ref)
        .bind(company_id)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
    remap_customers_of(deps, tx, &p.account_ref).await
}

/// Asks for the mapping of every customer currently linked to the account.
async fn remap_customers_of(
    deps: &RevenueDeps,
    tx: &mut Tx,
    account_ref: &str,
) -> Result<(), wrapt_revenue_api::RevenueError> {
    let customers: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT source_id, stripe_customer_id FROM revenue.customer_link
         WHERE account_ref = $1 AND valid_to IS NULL ORDER BY source_id, stripe_customer_id",
    )
    .bind(account_ref)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    for (source_id, customer) in customers {
        enqueue_map(
            deps,
            tx,
            &MapArgs {
                source_id: Some(source_id),
                customer: Some(customer),
            },
        )
        .await?;
    }
    Ok(())
}
