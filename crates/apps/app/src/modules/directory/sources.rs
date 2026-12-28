//! The creation sources of the first-party plugins (ADR-0126 section 6): what each asks the
//! Directory for, and what each has from before its switch, for an administrator's back-fill.
//! A new arrival and an earlier record go through the same request, so both keep the same data.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_analytics_api::{
    EarlierPersons, PersonDirectory, PropertyDirectory, PropertyKind, Touch,
};
use wrapt_core::Ctx;
use wrapt_crm_api::Participant;
use wrapt_directory::{BackfillSource, BackfillSources};
use wrapt_directory_api::{
    AssertionMethod, BackfillCandidate, BackfillCandidates, BackfillPage, BackfillRequest,
    CreationPolicy, DirectoryError, DirectoryResolver, EnsureOrganization, EnsurePerson,
    MeetingOverride, OrganizationLink, SourceArrival,
};
use wrapt_revenue::PayingCustomer;
use wrapt_web::{SourceVisitor, VisitorSource};

use super::creation::Creator;
use super::resolve;
use crate::Platform;

/// Sign-ups for a product.
pub(crate) const PRODUCT_SIGNUPS: &str = "web-analytics.product_signups";
/// Visitors who gave their address without a form.
pub(crate) const IDENTIFIED_VISITORS: &str = "web-analytics.identified_visitors";

/// The external guests of a meeting.
pub(crate) const MEETING_GUESTS: &str = "meetings.guests";

/// Stripe customers with a paid subscription.
pub(crate) const PAYING_CUSTOMERS: &str = "revenue.paying_customers";

/// The source of a visitor, as Web's manifest names it.
pub(crate) const fn visitor_source(source: VisitorSource) -> &'static str {
    match source {
        VisitorSource::ProductSignups => PRODUCT_SIGNUPS,
        VisitorSource::IdentifiedVisitors => IDENTIFIED_VISITORS,
    }
}

/// What a source keeps of a visit: how the visitor came, and when.
fn visit(touch: Option<&Touch>) -> Value {
    touch.map_or(Value::Null, |t| json!({"channel": t.channel, "at": t.at}))
}

/// What Web asks for a visitor. The evidence holds what the statement names: the product or the
/// site and times. The product user id is an identifier Analytics places on the person.
pub(crate) fn visitor_request(
    visitor: &SourceVisitor<'_>,
    project: Uuid,
    arrival: SourceArrival,
) -> EnsurePerson {
    let evidence = match visitor.source {
        VisitorSource::ProductSignups => {
            json!({"product": visitor.namespace, "signed_up_at": visitor.arrived})
        }
        VisitorSource::IdentifiedVisitors => json!({
            "site": visitor.namespace,
            "first_visit": visit(visitor.first_touch),
            "last_visit": visit(visitor.last_touch),
        }),
    };
    EnsurePerson {
        project,
        email: visitor.email.to_owned(),
        display_name: visitor.name.map(str::to_owned),
        policy: CreationPolicy::IfSourceEnabled {
            source: visitor_source(visitor.source).to_owned(),
            arrival,
            evidence,
        },
        method: AssertionMethod::EmailExact,
        organization: OrganizationLink::ByDomain,
    }
}

/// What Meetings asks for a guest: the evidence says which meeting.
pub(crate) fn guest_request(
    guest: &Participant,
    meeting_ref: &str,
    project: Uuid,
    arrival: SourceArrival,
) -> EnsurePerson {
    EnsurePerson {
        project,
        email: guest.email.clone(),
        display_name: guest.display_name.clone(),
        policy: CreationPolicy::IfSourceEnabled {
            source: MEETING_GUESTS.to_owned(),
            arrival,
            evidence: json!({"meeting": meeting_ref}),
        },
        method: AssertionMethod::Meeting,
        organization: OrganizationLink::ByDomain,
    }
}

/// What Revenue asks for a customer that pays. The Stripe customer id is an identifier Revenue
/// places on the organization with the link.
pub(crate) fn paying_request(
    customer: &PayingCustomer,
    project: Uuid,
    arrival: SourceArrival,
) -> EnsureOrganization {
    EnsureOrganization {
        project,
        hint: customer.domain.clone(),
        name: customer.name.clone().unwrap_or_default(),
        source: PAYING_CUSTOMERS.to_owned(),
        arrival,
        evidence: json!({}),
    }
}

/// The sources whose earlier records can be added.
pub(crate) fn wired(p: &Platform) -> Arc<BackfillSources> {
    let mut writers = super::writers(p);
    let mut wired = BackfillSources::new();
    let web = Creator::new(p, "web-analytics", wrapt_web::SCHEMA);
    let analytics =
        Arc::new(crate::modules::analytics::gated(p).with_projects(Arc::new(p.projects.clone())));
    if let Some(writer) = writers.remove("web-analytics") {
        for source in [
            VisitorSource::ProductSignups,
            VisitorSource::IdentifiedVisitors,
        ] {
            wired.insert(
                visitor_source(source).to_owned(),
                BackfillSource {
                    schema: wrapt_web::SCHEMA,
                    writer: writer.clone(),
                    candidates: Arc::new(EarlierVisitors {
                        source,
                        creator: web.clone(),
                        persons: analytics.clone(),
                        properties: analytics.clone(),
                    }),
                },
            );
        }
    }
    if let Some(writer) = writers.remove("meetings") {
        wired.insert(
            MEETING_GUESTS.to_owned(),
            BackfillSource {
                schema: wrapt_meetings::SCHEMA,
                writer,
                candidates: Arc::new(EarlierGuests {
                    creator: Creator::new(p, "meetings", wrapt_meetings::SCHEMA),
                    meetings: crate::modules::meetings::deps(p),
                    rules: resolve::resolver(p),
                }),
            },
        );
    }
    if let Some(writer) = writers.remove("revenue") {
        wired.insert(
            PAYING_CUSTOMERS.to_owned(),
            BackfillSource {
                schema: wrapt_revenue::SCHEMA,
                writer,
                candidates: Arc::new(EarlierPaying {
                    creator: Creator::new(p, "revenue", wrapt_revenue::SCHEMA),
                    revenue: crate::modules::revenue::deps(p),
                }),
            },
        );
    }
    Arc::new(wired)
}

/// A list is answered only while the Directory serves: before that, or while its copy of the
/// CRM's rows is behind, somebody known would be counted as new.
async fn serving(creator: &Creator, cx: &Ctx) -> Result<(), DirectoryError> {
    if creator.serves(cx).await {
        Ok(())
    } else {
        Err(DirectoryError::Unavailable)
    }
}

/// A place in a list by id.
fn place(after: Option<&str>) -> Result<Option<Uuid>, DirectoryError> {
    after
        .map(|a| a.parse().map_err(|_| misplaced()))
        .transpose()
}

fn misplaced() -> DirectoryError {
    DirectoryError::Invalid("the place in the list is not one of this source".to_owned())
}

/// The plugin's transaction the Directory creates a record in.
fn own(tx: &mut (dyn std::any::Any + Send)) -> Result<&mut wrapt_db::Tx, DirectoryError> {
    tx.downcast_mut().ok_or(DirectoryError::NotATransaction)
}

fn unread(error: &dyn std::fmt::Display) -> DirectoryError {
    tracing::warn!(%error, "creation source: an earlier record could not be read again");
    DirectoryError::Unavailable
}

fn address_of(request: &BackfillRequest) -> Option<&str> {
    match request {
        BackfillRequest::Person(person) => Some(&person.email),
        BackfillRequest::Organization(_) => None,
    }
}

/// The visitors Analytics knows from before the switch.
struct EarlierVisitors {
    source: VisitorSource,
    creator: Creator,
    persons: Arc<dyn PersonDirectory>,
    properties: Arc<dyn PropertyDirectory>,
}

#[async_trait]
impl BackfillCandidates for EarlierVisitors {
    async fn page(
        &self,
        cx: &Ctx,
        after: Option<&str>,
        limit: u32,
    ) -> Result<BackfillPage, DirectoryError> {
        let failed = |error| {
            tracing::warn!(%error, "creation source: the visitors could not be listed");
            DirectoryError::Unavailable
        };
        serving(&self.creator, cx).await?;
        // A product counts for a sign-up and only a site for a visitor.
        let homes: HashMap<String, Option<Uuid>> = self
            .properties
            .properties(cx)
            .await
            .map_err(failed)?
            .into_iter()
            .filter(|p| self.source == VisitorSource::ProductSignups || p.kind == PropertyKind::Web)
            .map(|p| (p.namespace, p.project_id))
            .collect();
        let which = match self.source {
            VisitorSource::ProductSignups => EarlierPersons::SignedUp,
            VisitorSource::IdentifiedVisitors => EarlierPersons::KnownByEmail,
        };
        let page = self
            .persons
            .earlier(cx, which, place(after)?, limit)
            .await
            .map_err(failed)?;
        let mut candidates = Vec::with_capacity(page.persons.len());
        for person in &page.persons {
            let card = &person.card;
            let (Some(email), Some(home)) = (&card.email, homes.get(&card.namespace)) else {
                continue;
            };
            let visitor = SourceVisitor {
                source: self.source,
                namespace: &card.namespace,
                email,
                name: card.name.as_deref(),
                arrived: person.arrived,
                first_touch: card.first_touch.as_ref(),
                last_touch: card.last_touch.as_ref(),
            };
            let project = self.creator.source_project(cx, *home).await?;
            candidates.push(BackfillCandidate {
                cursor: card.person_id.to_string(),
                request: BackfillRequest::Person(visitor_request(
                    &visitor,
                    project,
                    SourceArrival::Backfill,
                )),
            });
        }
        Ok(BackfillPage {
            candidates,
            outside_retention: page.outside_retention,
            next: page.next.map(|id| id.to_string()),
        })
    }

    async fn still_listed(
        &self,
        cx: &Ctx,
        _: &mut (dyn std::any::Any + Send),
        candidate: &BackfillCandidate,
    ) -> Result<bool, DirectoryError> {
        // The identities are in another plugin's tables. One that ends right after this answer
        // leaves the person to the job that ends the statements of a visitor.
        let (Some(person), Some(email)) = (
            place(Some(&candidate.cursor))?,
            address_of(&candidate.request),
        ) else {
            return Ok(false);
        };
        let kept = self
            .persons
            .kept_addresses(cx, &[email.to_owned()])
            .await
            .map_err(|error| unread(&error))?;
        Ok(kept.iter().any(|k| k.person_id == person))
    }
}

/// The guests of the meetings that were matched before the switch.
struct EarlierGuests {
    creator: Creator,
    meetings: wrapt_meetings::MeetingsDeps,
    rules: Arc<dyn DirectoryResolver>,
}

#[async_trait]
impl BackfillCandidates for EarlierGuests {
    async fn page(
        &self,
        cx: &Ctx,
        after: Option<&str>,
        limit: u32,
    ) -> Result<BackfillPage, DirectoryError> {
        serving(&self.creator, cx).await?;
        let page = wrapt_meetings::earlier_guests(&self.meetings, cx, after, limit)
            .await
            .map_err(|error| {
                tracing::warn!(%error, "creation source: the guests could not be listed");
                DirectoryError::Unavailable
            })?;
        // The rules of a match are the CRM's project's, as for a new meeting.
        let rules = self.creator.project(cx).await?;
        let mut nobody: HashMap<String, bool> = HashMap::new();
        let mut candidates = Vec::with_capacity(page.guests.len());
        for g in page.guests {
            let skipped = if let Some(known) = nobody.get(&g.meeting_ref) {
                *known
            } else {
                let to_nobody = self
                    .rules
                    .meeting_override(cx, rules, &g.meeting_ref)
                    .await?
                    == MeetingOverride::NoCompany;
                nobody.insert(g.meeting_ref.clone(), to_nobody);
                to_nobody
            };
            if skipped {
                continue;
            }
            let project = self.creator.source_project(cx, g.project).await?;
            candidates.push(BackfillCandidate {
                cursor: g.place,
                request: BackfillRequest::Person(guest_request(
                    &g.guest,
                    &g.meeting_ref,
                    project,
                    SourceArrival::Backfill,
                )),
            });
        }
        Ok(BackfillPage {
            candidates,
            outside_retention: page.outside_retention,
            next: page.next,
        })
    }

    async fn still_listed(
        &self,
        _: &Ctx,
        tx: &mut (dyn std::any::Any + Send),
        candidate: &BackfillCandidate,
    ) -> Result<bool, DirectoryError> {
        let Some(email) = address_of(&candidate.request) else {
            return Ok(false);
        };
        wrapt_meetings::is_earlier_guest(own(tx)?, &candidate.cursor, email)
            .await
            .map_err(|error| unread(&error))
    }
}

/// The customers that paid before the switch and have no company.
struct EarlierPaying {
    creator: Creator,
    revenue: wrapt_revenue::RevenueDeps,
}

#[async_trait]
impl BackfillCandidates for EarlierPaying {
    async fn page(
        &self,
        cx: &Ctx,
        after: Option<&str>,
        limit: u32,
    ) -> Result<BackfillPage, DirectoryError> {
        serving(&self.creator, cx).await?;
        let page = wrapt_revenue::earlier_paying_customers(&self.revenue, cx, after, limit)
            .await
            .map_err(|error| {
                tracing::warn!(%error, "creation source: the customers could not be listed");
                DirectoryError::Unavailable
            })?;
        let mut candidates = Vec::with_capacity(page.customers.len());
        for (cursor, customer) in page.customers {
            let project = self.creator.source_project(cx, customer.project).await?;
            candidates.push(BackfillCandidate {
                cursor,
                request: BackfillRequest::Organization(paying_request(
                    &customer,
                    project,
                    SourceArrival::Backfill,
                )),
            });
        }
        Ok(BackfillPage {
            candidates,
            // Revenue keeps the customers that pay; none is past a period.
            outside_retention: 0,
            next: page.next,
        })
    }

    async fn still_listed(
        &self,
        _: &Ctx,
        tx: &mut (dyn std::any::Any + Send),
        candidate: &BackfillCandidate,
    ) -> Result<bool, DirectoryError> {
        wrapt_revenue::is_earlier_paying_customer(own(tx)?, &candidate.cursor)
            .await
            .map_err(|error| unread(&error))
    }
}
