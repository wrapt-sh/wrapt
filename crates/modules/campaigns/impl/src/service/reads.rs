//! The reads behind C18 that are not already REST reads: touches of a person or a company and the
//! running campaigns. Both apply the viewer's visibility predicate in the statement.

use std::collections::BTreeMap;

use wrapt_authz::{Action, effective_classes, is_system};
use wrapt_campaigns_api::{
    Basis, CampaignStatus, CampaignSummary, CampaignType, CampaignsError, Touch,
};
use wrapt_core::principal::DataClass;
use wrapt_core::{Ctx, FieldError};

use super::{Failure, Service, unavailable};
use crate::repo::{self, TouchOf, TouchRow};

/// Whether the caller may identify people (`dc:crm.pii`).
pub(crate) fn may_identify(cx: &Ctx) -> bool {
    is_system(cx.principal()) || effective_classes(cx.principal()).contains(DataClass::CrmPii)
}

fn key_ok(key: &str, prefix: &str) -> bool {
    key.strip_prefix(prefix)
        .and_then(|n| n.strip_prefix('-'))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Groups link rows by campaign. People are named only when `identify`.
pub(crate) fn group(rows: Vec<TouchRow>, identify: bool) -> Vec<Touch> {
    #[derive(Default)]
    struct Acc {
        name: String,
        bases: BTreeMap<&'static str, Basis>,
        people: std::collections::BTreeSet<String>,
        last: Option<wrapt_core::Timestamp>,
    }
    let mut order: Vec<i64> = Vec::new();
    let mut by: BTreeMap<i64, Acc> = BTreeMap::new();
    for r in rows {
        let acc = by.entry(r.number).or_insert_with(|| {
            order.push(r.number);
            Acc {
                name: r.name.clone(),
                ..Acc::default()
            }
        });
        if let Some(b) = Basis::parse(&r.basis) {
            acc.bases.insert(b.as_str(), b);
        }
        acc.people.insert(r.person_key);
        acc.last = acc.last.max(r.last_touch_at);
    }
    let mut out: Vec<Touch> = order
        .into_iter()
        .filter_map(|n| by.remove(&n).map(|a| (n, a)))
        .map(|(n, a)| Touch {
            campaign_key: format!("MC-{n}"),
            campaign_name: a.name,
            bases: a.bases.into_values().collect(),
            leads: i64::try_from(a.people.len()).unwrap_or(i64::MAX),
            people: if identify {
                a.people.into_iter().collect()
            } else {
                Vec::new()
            },
            last_touch_at: a.last,
        })
        .collect();
    out.sort_by(|a, b| {
        b.last_touch_at
            .cmp(&a.last_touch_at)
            .then_with(|| a.campaign_key.cmp(&b.campaign_key))
    });
    out
}

impl Service {
    pub(crate) async fn touches_in(
        &self,
        cx: &Ctx,
        of: TouchOf<'_>,
    ) -> Result<Vec<Touch>, Failure> {
        self.module_access(cx, Action::Read)?;
        let (key, prefix, pointer) = match of {
            TouchOf::Person(k) => (k, "P", "/person_key"),
            TouchOf::Company(k) => (k, "C", "/company_key"),
        };
        if !key_ok(key, prefix) {
            return Err(CampaignsError::Invalid(vec![FieldError::new(
                pointer,
                "invalid_value",
                "The key is not valid.",
            )])
            .into());
        }
        let mut tx = self.begin_read(cx).await?;
        let rows = repo::touches(&mut tx, cx.principal(), of).await?;
        tx.rollback().await.map_err(Failure::from)?;
        Ok(group(rows, may_identify(cx)))
    }

    pub(crate) async fn list_active_in(&self, cx: &Ctx) -> Result<Vec<CampaignSummary>, Failure> {
        self.module_access(cx, Action::Read)?;
        let mut tx = self.begin_read(cx).await?;
        // A panel of other modules names no project: with isolation on it lists every project
        // the caller reaches with the module on.
        let all = self.in_project(Some("all".to_owned()));
        let scope = if cx.principal().projects.is_scoped() {
            all.collection(cx).await?
        } else {
            self.collection(cx).await?
        };
        let rows = repo::active_campaigns(&mut tx, cx.principal(), &scope).await?;
        tx.rollback().await.map_err(Failure::from)?;
        let owners: Vec<uuid::Uuid> = rows.iter().map(|r| r.owner_id).collect();
        let people = self.user_refs(owners).await?;
        rows.iter()
            .map(|r| {
                Ok(CampaignSummary {
                    key: r.key(),
                    name: r.name.clone(),
                    slug: r.slug.clone(),
                    campaign_type: CampaignType::parse(&r.kind)
                        .ok_or_else(|| unavailable("type"))?,
                    status: CampaignStatus::parse(&r.status)
                        .ok_or_else(|| unavailable("status"))?,
                    owner: people
                        .get(&r.owner_id)
                        .cloned()
                        .ok_or_else(|| unavailable("user"))?,
                    start: r.start_date,
                    end: r.end_date,
                })
            })
            .collect::<Result<_, CampaignsError>>()
            .map_err(Failure::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(n: i64, basis: &str, person: &str, at: Option<&str>) -> TouchRow {
        TouchRow {
            number: n,
            name: format!("Campaign {n}"),
            basis: basis.into(),
            person_key: person.into(),
            last_touch_at: at.map(|t| t.parse().unwrap()),
        }
    }

    #[test]
    fn touches_group_by_campaign_and_hide_people_without_pii() {
        let rows = vec![
            row(2, "touch", "P-1", Some("2026-11-02T10:00:00Z")),
            row(2, "manual", "P-2", None),
            row(2, "touch", "P-1", Some("2026-11-01T10:00:00Z")),
            row(1, "code", "P-1", Some("2026-11-03T10:00:00Z")),
        ];
        let clear = group(rows, true);
        assert_eq!(clear.len(), 2);
        assert_eq!(clear[0].campaign_key, "MC-1");
        assert_eq!(clear[1].campaign_key, "MC-2");
        assert_eq!(clear[1].leads, 2);
        assert_eq!(clear[1].people, vec!["P-1".to_owned(), "P-2".to_owned()]);
        assert_eq!(clear[1].bases, vec![Basis::Manual, Basis::Touch]);
        assert_eq!(
            clear[1].last_touch_at,
            Some("2026-11-02T10:00:00Z".parse().unwrap())
        );
    }

    #[test]
    fn people_are_empty_without_pii_but_counts_remain() {
        let masked = group(vec![row(1, "touch", "P-9", None)], false);
        assert_eq!(masked[0].leads, 1);
        assert!(masked[0].people.is_empty());
        assert_eq!(masked[0].campaign_name, "Campaign 1");
    }

    #[test]
    fn keys_are_checked() {
        assert!(key_ok("P-12", "P"));
        assert!(!key_ok("P-", "P"));
        assert!(!key_ok("C-1", "P"));
        assert!(!key_ok("P-1x", "P"));
    }
}
