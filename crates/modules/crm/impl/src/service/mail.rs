//! The mail feed (ML1b, plan Task 13): [`MailFeed`] turns a mail a person sent from Wrapt into
//! an `email.sent` timeline item on each company it concerns.
//!
//! Resolution: `subject_refs` first (a person key gives the person and their current companies,
//! a company key the company); only when they name no live company are the recipients matched,
//! by address and by domain, with the same lookups as `resolve_person` and never creating a
//! person or a company. No company, no item: [`FeedOutcome::Unmatched`].
//!
//! The item stores the subject and the recipients' names in full; the reader (`read_items`)
//! shows them only to someone who may read the mail's source, and a stub otherwise. The item's
//! class is `crm.pii`, which for this kind is ordinary contact data (readable by anyone who may
//! read the company), not `dc:revenue`.

use std::collections::BTreeMap;

use async_trait::async_trait;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_crm_api::{CrmError, FeedOutcome, MailFact, MailFeed, PERSON};
use wrapt_db::Tx;

use super::{Failure, Service, in_tx, timeline::NewItem};
use crate::repo::{self, Which};

/// The item kind.
pub(crate) const EMAIL_SENT: &str = "email.sent";
const CLASS: &str = "crm.pii";

#[async_trait]
impl MailFeed for Service {
    async fn apply(&self, cx: &Ctx, fact: MailFact) -> Result<FeedOutcome, CrmError> {
        self.apply_in(cx, fact, None).await
    }

    async fn apply_in(
        &self,
        cx: &Ctx,
        fact: MailFact,
        project: Option<Uuid>,
    ) -> Result<FeedOutcome, CrmError> {
        self.available()?;
        let s = self.in_project_id(project);
        let project = s.project(cx, false).await?;
        let explicit = project_filter(&s, project);
        let (caller, s) = (cx.clone(), s);
        Ok(in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, fact) = (s.clone(), caller.clone(), fact.clone());
            Box::pin(async move { s.apply_mail(tx, &cx, project, explicit, &fact).await })
        })
        .await?)
    }
}

/// The project that restricts the companies a fact names: only when the caller named one.
fn project_filter(s: &Service, project: Uuid) -> Option<Uuid> {
    s.named_project().map(|_| project)
}

/// A company the mail concerns, with the person to show on its item.
struct Target {
    company: Uuid,
    deal: Option<Uuid>,
    person: Option<Uuid>,
}

impl Service {
    async fn apply_mail(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        project: Uuid,
        only: Option<Uuid>,
        fact: &MailFact,
    ) -> Result<FeedOutcome, Failure> {
        let mut names: BTreeMap<String, String> = BTreeMap::new();
        let mut targets = self
            .mail_targets_from_refs(tx, only, &fact.subject_refs)
            .await?;
        if targets.is_empty() {
            targets = self
                .mail_targets_from_recipients(tx, cx, project, only, fact, &mut names)
                .await?;
        } else {
            self.mail_names(tx, cx, project, fact, &mut names).await?;
        }
        if targets.is_empty() {
            return Ok(FeedOutcome::Unmatched);
        }
        let label = |addresses: &[String]| -> Vec<String> {
            addresses
                .iter()
                .map(|a| names.get(&a.to_lowercase()).unwrap_or(a).clone())
                .collect()
        };
        let mut payload = json!({
            "sender": {"user_key": fact.sender.user_key, "name": fact.sender.name},
            "subject": fact.subject,
            "to_names": label(&fact.to),
            "cc_names": label(&fact.cc),
        });
        if let Some(source) = &fact.source {
            let mut value = json!({"kind": source.kind, "ref": source.reference});
            if let Some(campaign) = &source.campaign_ref {
                value["campaign_ref"] = json!(campaign);
            }
            payload["source"] = value;
        }
        let mut fresh = false;
        for t in &targets {
            let key = format!("{EMAIL_SENT}:{}:{}", fact.receipt_id, t.company);
            // A mail with no source follows the access of the company it is on.
            let (visibility_ref, visibility_entity_id) =
                match (&fact.visibility_ref, fact.visibility_entity_id) {
                    (Some(reference), Some(id)) => (reference.clone(), id),
                    _ => (
                        repo::key_of(tx, "company", t.company)
                            .await?
                            .unwrap_or_default(),
                        t.company,
                    ),
                };
            let item = NewItem {
                company_id: t.company,
                deal_id: t.deal,
                person_id: t.person,
                occurred_at: fact.sent_at,
                kind: EMAIL_SENT.to_owned(),
                source_module: "outreach",
                subject_ref: None,
                visibility_ref,
                visibility_entity_id,
                dedupe_key: key.clone(),
                payload: payload.clone(),
            };
            if self.insert_item(tx, &item).await? {
                fresh = true;
                sqlx::query("UPDATE crm.timeline_item SET data_class = $2 WHERE dedupe_key = $1")
                    .bind(&key)
                    .bind(CLASS)
                    .execute(&mut **tx)
                    .await?;
            }
        }
        Ok(if fresh {
            FeedOutcome::Applied
        } else {
            FeedOutcome::Duplicate
        })
    }

    /// The companies the person sent from: a `C-n` is the company, a `P-n` the person's current
    /// companies (a merged person is their survivor).
    async fn mail_targets_from_refs(
        &self,
        tx: &mut Tx,
        only: Option<Uuid>,
        refs: &[String],
    ) -> Result<Vec<Target>, Failure> {
        let mut by_company: Vec<(Uuid, Option<Uuid>)> = Vec::new();
        let companies = self.companies_of(tx, None, refs).await?;
        by_company.extend(companies.into_iter().map(|(c, _)| (c, None)));
        for r in refs {
            let Some(Which::Number(n)) = repo::parse_key(PERSON, r) else {
                continue;
            };
            let id: Option<Uuid> = sqlx::query_scalar(
                "SELECT id FROM crm.person WHERE number = $1 AND deleted_at IS NULL \
                 AND origin <> 'directory'",
            )
            .bind(n)
            .fetch_optional(&mut **tx)
            .await?;
            let Some(id) = id else { continue };
            let id = repo::canonical_person(tx, id).await?;
            let active: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM crm.person WHERE id = $1 AND status = 'active' \
                 AND deleted_at IS NULL)",
            )
            .bind(id)
            .fetch_one(&mut **tx)
            .await?;
            if !active {
                continue;
            }
            let affiliated: Vec<Uuid> = sqlx::query_scalar(
                "SELECT company_id FROM crm.affiliation WHERE person_id = $1 AND is_current \
                 ORDER BY created_at, company_id",
            )
            .bind(id)
            .fetch_all(&mut **tx)
            .await?;
            by_company.extend(affiliated.into_iter().map(|c| (c, Some(id))));
        }
        self.finish_targets(tx, only, by_company).await
    }

    async fn mail_targets_from_recipients(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        project: Uuid,
        only: Option<Uuid>,
        fact: &MailFact,
        names: &mut BTreeMap<String, String>,
    ) -> Result<Vec<Target>, Failure> {
        let mut by_company: Vec<(Uuid, Option<Uuid>)> = Vec::new();
        for address in fact.to.iter().chain(&fact.cc) {
            let r = self.recipient_in(tx, cx, project, address).await?;
            if let Some((id, name)) = &r.person {
                if !name.is_empty() {
                    names.insert(address.to_lowercase(), name.clone());
                }
                by_company.extend(r.companies.iter().map(|c| (*c, Some(*id))));
            } else {
                by_company.extend(r.companies.iter().map(|c| (*c, None)));
            }
        }
        self.finish_targets(tx, only, by_company).await
    }

    /// The recipients' names, for the item's text when the companies came from `subject_refs`.
    async fn mail_names(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        project: Uuid,
        fact: &MailFact,
        names: &mut BTreeMap<String, String>,
    ) -> Result<(), Failure> {
        for address in fact.to.iter().chain(&fact.cc) {
            if let Some((_, name)) = self.recipient_in(tx, cx, project, address).await?.person
                && !name.is_empty()
            {
                names.insert(address.to_lowercase(), name);
            }
        }
        Ok(())
    }

    /// One target per live company (a merged one is its survivor), keeping the first person
    /// found for it.
    async fn finish_targets(
        &self,
        tx: &mut Tx,
        only: Option<Uuid>,
        found: Vec<(Uuid, Option<Uuid>)>,
    ) -> Result<Vec<Target>, Failure> {
        let ids: Vec<Uuid> = found.iter().map(|(c, _)| *c).collect();
        let mut live = self.live_with_deal(tx, &ids).await?;
        if let Some(project) = only {
            // The caller named a project: a company of another one is not this fact's.
            let ids: Vec<Uuid> = live.iter().map(|(c, _)| *c).collect();
            let mut q = sqlx::QueryBuilder::new("SELECT id FROM crm.company WHERE id = ANY(");
            q.push_bind(ids).push(") AND origin <> 'directory' AND ");
            repo::push_in_project(&mut q, "project_id", project);
            let keep: Vec<Uuid> = q.build_query_scalar().fetch_all(&mut **tx).await?;
            live.retain(|(c, _)| keep.contains(c));
        }
        let mut out = Vec::new();
        for (company, deal) in live {
            let mut person = None;
            for (c, p) in &found {
                if p.is_some() && repo::canonical_company(tx, *c).await? == company {
                    person = *p;
                    break;
                }
            }
            out.push(Target {
                company,
                deal,
                person,
            });
        }
        Ok(out)
    }
}

/// The payload a reader sees when they may not read the mail's source: the sender, nothing else.
pub(crate) fn redacted(payload: &Value) -> Value {
    json!({
        "sender": payload.get("sender").cloned().unwrap_or(Value::Null),
        "to_names": [],
        "cc_names": [],
        "redacted": true,
    })
}
