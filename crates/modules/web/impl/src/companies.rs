//! Company visits and the visitor view (DT5c D12, tasks 12 and 13, ADR-0066, ADR-0009): the
//! three REST reports and the data behind the `web.company_visits` and `web.visitor_journey`
//! tools. Numbers come from the analytics port `CompanyActivity`, which has no REST route of its
//! own; every CRM company that leaves this module passes the CRM's `CompanyDirectory` as the
//! caller: a row of a company the caller cannot read is dropped and counted in
//! `hidden_count`, the detail of one answers `404`, and a journey session shows it without id,
//! key or name.

use std::collections::{BTreeMap, BTreeSet};

use jiff::Span;
use jiff::civil::Date as CivilDate;
use jiff::tz::TimeZone;
use uuid::Uuid;
use wrapt_analytics_api::{
    COMPANIES_PAGE_MAX, CompaniesPage, CompaniesRequest, CompanyActivityRow, CompanySel,
    CompanySource, DayZone, JourneyRequest, JourneySession, JourneyTarget, PersonCard,
    PropertyKind, TimeRange,
};
use wrapt_authz::Action;
use wrapt_core::principal::DataClass;
use wrapt_core::{Ctx, Date, FieldError, Timestamp};
use wrapt_crm_api::{CompanyBrief, CrmError, MAX_COMPANY_BRIEFS};
use wrapt_web_api::{
    BuyingSignalRef, CompanyDay, CompanyDetail, CompanyPageViews, CompanyPerson, CompanyRef,
    CompanyStage, CompanyVisitRow, CompanyVisits, ReportRange, VisitorEvent, VisitorPage,
    VisitorPerson, VisitorSession, VisitorTouch, VisitorView, WebError,
};

use crate::reports::{bounds, civil, query_error, resolve_range};
use crate::service::{Prop, Service, unavailable};

/// Pages per company in the list.
const LIST_TOP_PAGES: u32 = 5;
/// Pages per company in the detail.
const DETAIL_TOP_PAGES: u32 = 10;
/// The most rows the list returns (the request's `limit` is at most this).
pub const LIMIT_MAX: u32 = 500;
/// The default `limit`.
pub const LIMIT_DEFAULT: u32 = 100;
/// A safety stop for the paging loop: 200 pages of 500 rows.
const MAX_PAGES: usize = 200;
/// The most days a long range of the tools has (25 months of retention).
const LONG_RANGE_MAX: i64 = 762;
/// The journey range of the visitor view when the request names none.
const VISITOR_DEFAULT_RANGE: &str = "90d";

/// The query string of the companies reports, before validation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompaniesQuery {
    /// `7d`, `30d` (default) or `90d`; the tools also take `Nd` up to 762 days.
    pub range: Option<String>,
    /// First day of a custom range.
    pub from: Option<String>,
    /// Last day of a custom range.
    pub to: Option<String>,
    /// `identified` or `account`.
    pub identified_by: Option<String>,
    /// `in` (companies in the CRM) or `out` (unknown domains).
    pub crm: Option<String>,
    /// How many rows, at most 500 (default 100).
    pub limit: Option<String>,
    /// Only this company: a CRM key (`C-7`) or a domain (tools).
    pub company: Option<String>,
    /// Accept `Nd` ranges beyond 90 days (tools).
    pub long_ranges: bool,
}

impl CompaniesQuery {
    /// Reads the raw query string.
    ///
    /// # Errors
    /// An unknown parameter or one given twice (`422` at `/{name}`).
    pub fn from_query(query: &str) -> Result<Self, WebError> {
        let mut out = Self::default();
        for (name, value) in form_urlencoded::parse(query.as_bytes()) {
            let slot = match name.as_ref() {
                "range" => &mut out.range,
                "from" => &mut out.from,
                "to" => &mut out.to,
                "identified_by" => &mut out.identified_by,
                "crm" => &mut out.crm,
                "limit" => &mut out.limit,
                other => {
                    return Err(bad(
                        &format!("/{other}"),
                        "unknown_parameter",
                        "unknown query parameter",
                    ));
                }
            };
            if slot.replace(value.into_owned()).is_some() {
                return Err(bad(
                    &format!("/{name}"),
                    "duplicate_parameter",
                    "give this parameter once",
                ));
            }
        }
        Ok(out)
    }
}

fn bad(pointer: &str, code: &str, message: &str) -> WebError {
    WebError::Validation(vec![FieldError::new(pointer, code, message)])
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CrmFilter {
    In,
    Out,
}

/// A validated request.
struct Plan {
    range: ReportRange,
    identified_by: Option<CompanySource>,
    crm: Option<CrmFilter>,
    limit: usize,
}

fn plan(q: &CompaniesQuery, today: CivilDate) -> Result<Plan, WebError> {
    let range = match q.range.as_deref() {
        Some(r) if q.long_ranges && q.from.is_none() && q.to.is_none() => long_range(r, today)?,
        other => resolve_range(other, q.from.as_deref(), q.to.as_deref(), today)?,
    };
    let identified_by = match q.identified_by.as_deref() {
        None => None,
        Some(name) => Some(CompanySource::parse(name).ok_or_else(|| {
            bad(
                "/identified_by",
                "invalid_value",
                "`identified_by` is `identified` or `account`",
            )
        })?),
    };
    let crm = match q.crm.as_deref() {
        None => None,
        Some("in") => Some(CrmFilter::In),
        Some("out") => Some(CrmFilter::Out),
        Some(_) => return Err(bad("/crm", "invalid_value", "`crm` is `in` or `out`")),
    };
    let limit = match q.limit.as_deref() {
        None => LIMIT_DEFAULT,
        Some(text) => text
            .parse::<u32>()
            .ok()
            .filter(|n| (1..=LIMIT_MAX).contains(n))
            .ok_or_else(|| bad("/limit", "invalid_value", "`limit` is 1 to 500"))?,
    };
    Ok(Plan {
        range,
        identified_by,
        crm,
        limit: limit as usize,
    })
}

/// `Nd`: the last N days ending today (the tools; at most 25 months).
fn long_range(text: &str, today: CivilDate) -> Result<ReportRange, WebError> {
    let days = text
        .strip_suffix('d')
        .and_then(|n| n.parse::<i64>().ok())
        .filter(|n| (1..=LONG_RANGE_MAX).contains(n))
        .ok_or_else(|| {
            bad(
                "/range",
                "invalid_value",
                "`range` is 7d, 30d, 90d or Nd up to 762d",
            )
        })?;
    let start = today
        .checked_sub(Span::new().days(days - 1))
        .map_err(unavailable)?;
    Ok(ReportRange {
        from: Date::from_jiff(start).map_err(unavailable)?,
        to: Date::from_jiff(today).map_err(unavailable)?,
        days: u32::try_from(days).unwrap_or(30),
    })
}

/// The properties and time zone a companies read covers.
struct Scope {
    /// The property when one was named: its zone and namespace apply.
    prop: Option<Prop>,
    /// The slugs read.
    slugs: Vec<String>,
    /// The properties checked for `has_data`.
    all: Vec<Prop>,
    tz: TimeZone,
}

/// The CRM companies the caller may read among the rows' ids.
#[derive(Default)]
struct Visible {
    by_id: BTreeMap<Uuid, CompanyRef>,
    by_key: BTreeMap<String, CompanyRef>,
}

impl Visible {
    fn of(&self, id: Uuid, key: Option<&str>) -> Option<&CompanyRef> {
        self.by_id
            .get(&id)
            .or_else(|| key.and_then(|k| self.by_key.get(k)))
    }
}

fn company_ref(brief: CompanyBrief) -> CompanyRef {
    CompanyRef {
        id: brief.id,
        key: brief.key,
        name: brief.name,
        stage: brief.stage.map(|s| CompanyStage {
            key: s.key,
            label: s.label,
        }),
    }
}

/// Whether the caller holds `dc:analytics.pii` (or is the system).
pub(crate) fn has_pii(cx: &Ctx) -> bool {
    let p = cx.principal();
    p.is_system() || p.data_classes.contains(DataClass::AnalyticsPii)
}

fn page_views(r: &CompanyActivityRow) -> Vec<CompanyPageViews> {
    r.top_pages
        .iter()
        .map(|p| CompanyPageViews {
            path: p.path.clone(),
            views: p.views,
        })
        .collect()
}

fn row_of(
    r: &CompanyActivityRow,
    company: Option<CompanyRef>,
    buying_signal: Option<BuyingSignalRef>,
) -> CompanyVisitRow {
    CompanyVisitRow {
        company,
        domain: r.company_domain.clone(),
        people: r.people,
        pageviews: r.pageviews,
        sessions: r.sessions,
        top_pages: page_views(r),
        last_seen: r.last_seen,
        identified_by: r.sources.iter().map(|s| s.as_str().to_owned()).collect(),
        buying_signal,
    }
}

/// A company or domain the caller named: a CRM key (`C-7`, any case) or a domain.
fn matches_name(row: &CompanyActivityRow, name: &str) -> bool {
    let name = name.trim();
    let is_key = name
        .strip_prefix(['C', 'c'])
        .and_then(|rest| rest.strip_prefix('-'))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    if is_key {
        row.company_key
            .as_deref()
            .is_some_and(|k| k.eq_ignore_ascii_case(name))
    } else {
        !row.company_domain.is_empty() && row.company_domain.eq_ignore_ascii_case(name)
    }
}

fn selector(row: &CompanyActivityRow) -> Option<CompanySel> {
    match row.company_id {
        Some(id) => Some(CompanySel::Id { id }),
        None if !row.company_domain.is_empty() => Some(CompanySel::Domain {
            domain: row.company_domain.clone(),
        }),
        None => None,
    }
}

fn visitor_touch(t: wrapt_analytics_api::Touch) -> VisitorTouch {
    VisitorTouch {
        channel: t.channel,
        source: t.source,
        medium: t.medium,
        campaign: t.campaign,
        landing_path: t.landing_path,
        at: t.at,
    }
}

fn visitor_person(card: PersonCard) -> VisitorPerson {
    VisitorPerson {
        person_id: card.person_id,
        name: card.name,
        email: card.email,
        email_domain: card.email_domain,
        company_hint: card.company_hint,
        crm_person_key: card.crm_person_key,
        first_seen: card.first_seen,
        first_touch: card.first_touch.map(visitor_touch),
        last_touch: card.last_touch.map(visitor_touch),
    }
}

fn visitor_session(s: JourneySession, visible: &Visible) -> VisitorSession {
    let (company, company_hidden) = match s.company_id {
        None => (None, false),
        Some(id) => match visible.of(id, None) {
            Some(c) => (Some(c.clone()), false),
            None => (None, true),
        },
    };
    VisitorSession {
        session_key: s.session_key,
        property: s.property,
        person_id: s.person_id,
        started_at: s.started_at,
        ended_at: s.ended_at,
        channel: s.channel,
        utm_source: s.utm_source,
        utm_medium: s.utm_medium,
        utm_campaign: s.utm_campaign,
        referrer_domain: s.referrer_domain,
        click_id_type: s.click_id_type,
        entry_path: s.entry_path,
        pageviews: s.pageviews,
        goals: s.goals,
        company,
        company_hidden,
        company_source: s.company_source,
        pages: s
            .pages
            .into_iter()
            .map(|p| VisitorPage {
                path: p.path,
                at: p.at,
            })
            .collect(),
        events: s
            .events
            .into_iter()
            .map(|e| VisitorEvent {
                event: e.event,
                at: e.at,
                path: e.path,
            })
            .collect(),
    }
}

fn directory_unavailable(error: &CrmError) -> WebError {
    unavailable(error)
}

/// What the journey of a company holds: the report and its sessions.
pub(crate) struct CompanyJourney {
    /// The detail, with the people for PII holders.
    pub(crate) detail: CompanyDetail,
    /// The sessions of the company's people, newest first.
    pub(crate) sessions: Vec<VisitorSession>,
}

impl Service {
    /// The CRM companies among `ids` that the caller may read, through the CRM's own visibility.
    /// A CRM that is off or an id the caller cannot read gives nothing.
    async fn visible_companies(&self, cx: &Ctx, ids: &BTreeSet<Uuid>) -> Result<Visible, WebError> {
        let mut out = Visible::default();
        // The CRM plugin is off: no company is visible through it (the rows keep their ids).
        let Some(directory) = self.deps.companies.get() else {
            return Ok(out);
        };
        let ids: Vec<Uuid> = ids.iter().copied().collect();
        for chunk in ids.chunks(MAX_COMPANY_BRIEFS) {
            let briefs = match directory.company_briefs(cx, chunk).await {
                Ok(briefs) => briefs,
                Err(CrmError::Disabled) => Vec::new(),
                Err(other) => return Err(directory_unavailable(&other)),
            };
            for brief in briefs {
                let c = company_ref(brief);
                out.by_key.insert(c.key.clone(), c.clone());
                out.by_id.insert(c.id, c);
            }
        }
        Ok(out)
    }

    /// The buying signals of the rows inside the rules' window, by CRM key or domain: the
    /// orange dot of the Companies tab (`web.company_signal_state`).
    async fn buying_signals(
        &self,
        cx: &Ctx,
        rows: &[CompanyActivityRow],
    ) -> Result<BTreeMap<String, BuyingSignalRef>, WebError> {
        let mut texts: BTreeMap<String, String> = BTreeMap::new();
        for r in rows {
            if let Some(id) = r.company_id {
                texts.insert(
                    id.to_string(),
                    r.company_key.clone().unwrap_or_else(|| id.to_string()),
                );
            } else if !r.company_domain.is_empty() {
                texts.insert(r.company_domain.clone(), r.company_domain.clone());
            }
        }
        let wanted: Vec<String> = texts.keys().cloned().collect();
        let found = crate::signals::recent_signals(&self.deps, cx, cx.now(), &wanted).await?;
        Ok(found
            .into_iter()
            .filter_map(|(text, (at, rule))| {
                texts
                    .get(&text)
                    .map(|key| (key.clone(), BuyingSignalRef { at, rule }))
            })
            .collect())
    }

    /// The slugs, zone and namespace a read covers: the named property, or every web property
    /// (in UTC) when none is named.
    async fn company_scope(&self, cx: &Ctx, property: Option<&str>) -> Result<Scope, WebError> {
        if let Some(slug) = property {
            let prop = self.property(cx, slug).await?;
            let tz = TimeZone::get(&prop.timezone).map_err(unavailable)?;
            return Ok(Scope {
                slugs: vec![prop.slug.clone()],
                all: vec![prop.clone()],
                prop: Some(prop),
                tz,
            });
        }
        let all = self
            .deps
            .properties
            .properties(cx)
            .await
            .map_err(crate::service::directory_error)?;
        let mut props = Vec::new();
        for p in all.into_iter().filter(|p| p.kind == PropertyKind::Web) {
            props.push(Prop {
                id: i16::try_from(p.id).map_err(unavailable)?,
                slug: p.slug,
                timezone: p.timezone,
                namespace: p.namespace,
                project: p.project_id,
            });
        }
        Ok(Scope {
            slugs: props.iter().map(|p| p.slug.clone()).collect(),
            all: props,
            prop: None,
            tz: TimeZone::UTC,
        })
    }

    /// Every row of `CompanyActivity::companies`, read page by page.
    #[allow(clippy::too_many_arguments)]
    async fn all_rows(
        &self,
        cx: &Ctx,
        scope: &Scope,
        range: (Timestamp, Timestamp),
        identified_by: Option<CompanySource>,
        companies: Option<Vec<CompanySel>>,
        include_people: bool,
        by_day: bool,
        top_pages: u32,
    ) -> Result<Vec<CompanyActivityRow>, WebError> {
        let mut out = Vec::new();
        let mut after = None;
        for _ in 0..MAX_PAGES {
            let page = self
                .deps
                .company_activity
                .companies(
                    cx,
                    CompaniesRequest {
                        properties: scope.slugs.clone(),
                        range: TimeRange::Between {
                            from: range.0,
                            to: range.1,
                        },
                        by_day,
                        tz: DayZone::Property,
                        companies: companies.clone(),
                        paths: None,
                        identified_by,
                        min_people: None,
                        min_pageviews: None,
                        include_people,
                        top_pages: Some(top_pages),
                        page: CompaniesPage {
                            after: after.take(),
                            limit: COMPANIES_PAGE_MAX,
                        },
                    },
                )
                .await
                .map_err(query_error)?;
            out.extend(page.rows);
            match page.next {
                Some(next) => after = Some(next),
                None => return Ok(out),
            }
        }
        tracing::warn!(
            rows = out.len(),
            "the companies read stopped at its page limit"
        );
        Ok(out)
    }

    async fn any_events(
        &self,
        cx: &Ctx,
        scope: &Scope,
        today: CivilDate,
    ) -> Result<bool, WebError> {
        for prop in &scope.all {
            let tz = TimeZone::get(&prop.timezone).map_err(unavailable)?;
            if self.ever_had_events(cx, prop, &tz, today).await? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The companies that visited, most people first (members and `web:read`; guests get `404`).
    /// Without a property every web property is read, in UTC (the tools).
    ///
    /// # Errors
    /// Disabled, not found, an invalid request or a failed read.
    pub async fn companies(
        &self,
        cx: &Ctx,
        property: Option<&str>,
        query: CompaniesQuery,
    ) -> Result<CompanyVisits, WebError> {
        self.gate(cx, Action::Read)?;
        let scope = self.company_scope(cx, property).await?;
        let today = cx.now().as_jiff().to_zoned(scope.tz.clone()).date();
        let plan = plan(&query, today)?;
        let label = scope
            .prop
            .as_ref()
            .map(|p| p.slug.clone())
            .unwrap_or_default();
        let empty = |has_data: bool| CompanyVisits {
            property: label.clone(),
            range: plan.range,
            rows: Vec::new(),
            hidden_count: 0,
            has_data,
        };
        if !self.deps.catalog_reads.store_configured() || scope.slugs.is_empty() {
            return Ok(empty(false));
        }
        let b = bounds(&scope.tz, civil(plan.range.from), civil(plan.range.to))?;
        let mut rows = self
            .all_rows(
                cx,
                &scope,
                b,
                plan.identified_by,
                None,
                false,
                false,
                LIST_TOP_PAGES,
            )
            .await?;
        match plan.crm {
            Some(CrmFilter::In) => rows.retain(|r| r.company_id.is_some()),
            Some(CrmFilter::Out) => rows.retain(|r| r.company_id.is_none()),
            None => {}
        }
        if let Some(name) = &query.company {
            rows.retain(|r| matches_name(r, name));
        }
        let ids: BTreeSet<Uuid> = rows.iter().filter_map(|r| r.company_id).collect();
        let visible = self.visible_companies(cx, &ids).await?;
        let mut hidden = 0_u64;
        let mut kept: Vec<(CompanyActivityRow, Option<CompanyRef>)> = Vec::new();
        for r in rows {
            match r.company_id {
                None => kept.push((r, None)),
                Some(id) => match visible.of(id, r.company_key.as_deref()) {
                    Some(c) => {
                        let c = c.clone();
                        kept.push((r, Some(c)));
                    }
                    None => hidden += 1,
                },
            }
        }
        kept.sort_by(|(a, ca), (b, cb)| {
            b.people
                .cmp(&a.people)
                .then(b.pageviews.cmp(&a.pageviews))
                .then_with(|| {
                    let name = |c: &Option<CompanyRef>, r: &CompanyActivityRow| {
                        c.as_ref()
                            .map_or_else(|| r.company_domain.clone(), |c| c.key.clone())
                    };
                    name(ca, a).cmp(&name(cb, b))
                })
        });
        kept.truncate(plan.limit);
        let activity: Vec<CompanyActivityRow> = kept.iter().map(|(r, _)| r.clone()).collect();
        let signals = self.buying_signals(cx, &activity).await?;
        let rows: Vec<CompanyVisitRow> = kept
            .into_iter()
            .map(|(r, c)| {
                let signal = signal_of(&signals, &r, c.as_ref());
                row_of(&r, c, signal)
            })
            .collect();
        let has_data = !rows.is_empty() || hidden > 0 || self.any_events(cx, &scope, today).await?;
        Ok(CompanyVisits {
            property: label,
            range: plan.range,
            rows,
            hidden_count: hidden,
            has_data,
        })
    }

    /// One company by CRM key (`C-n`) or domain: its row, daily numbers and, with
    /// `dc:analytics.pii`, its people. A CRM company the caller cannot read, or one without
    /// activity in the range, is `404`.
    ///
    /// # Errors
    /// Disabled, not found, an invalid request or a failed read.
    pub async fn company(
        &self,
        cx: &Ctx,
        property: &str,
        company: &str,
        query: CompaniesQuery,
    ) -> Result<CompanyDetail, WebError> {
        Ok(self
            .company_journey(cx, property, company, query, false)
            .await?
            .detail)
    }

    /// [`Self::company`] and, for a CRM company, the sessions of its people (needs
    /// `dc:analytics.pii` when `journey` is set).
    pub(crate) async fn company_journey(
        &self,
        cx: &Ctx,
        property: &str,
        company: &str,
        query: CompaniesQuery,
        journey: bool,
    ) -> Result<CompanyJourney, WebError> {
        self.gate(cx, Action::Read)?;
        let pii = has_pii(cx);
        if journey && !pii {
            return Err(WebError::PiiRequired);
        }
        let scope = self.company_scope(cx, Some(property)).await?;
        let prop = scope.prop.clone().ok_or(WebError::Internal)?;
        let today = cx.now().as_jiff().to_zoned(scope.tz.clone()).date();
        let plan = plan(&query, today)?;
        if !self.deps.catalog_reads.store_configured() {
            return Err(WebError::NotFound);
        }
        let b = bounds(&scope.tz, civil(plan.range.from), civil(plan.range.to))?;
        // The key is resolved against what the company did in the range; a company with no
        // activity there has no row to show.
        let found = self
            .all_rows(cx, &scope, b, None, None, false, false, 1)
            .await?
            .into_iter()
            .find(|r| matches_name(r, company))
            .ok_or(WebError::NotFound)?;
        let ids: BTreeSet<Uuid> = found.company_id.into_iter().collect();
        let visible = self.visible_companies(cx, &ids).await?;
        let company_ref = match found.company_id {
            None => None,
            Some(id) => Some(
                visible
                    .of(id, found.company_key.as_deref())
                    .cloned()
                    .ok_or(WebError::NotFound)?,
            ),
        };
        let sel = selector(&found).ok_or(WebError::NotFound)?;
        let mut rows = self
            .all_rows(
                cx,
                &scope,
                b,
                plan.identified_by,
                Some(vec![sel.clone()]),
                pii,
                false,
                DETAIL_TOP_PAGES,
            )
            .await?;
        let row = rows.pop().ok_or(WebError::NotFound)?;
        let daily = self
            .all_rows(
                cx,
                &scope,
                b,
                plan.identified_by,
                Some(vec![sel]),
                false,
                true,
                1,
            )
            .await?;
        let series = daily_series(&daily, plan.range, &scope.tz)?;

        let mut sessions = Vec::new();
        let mut people = Vec::new();
        if pii {
            if let Some(id) = row.company_id {
                let raw = self
                    .deps
                    .company_activity
                    .journey(
                        cx,
                        JourneyRequest {
                            namespace: prop.namespace.clone(),
                            target: JourneyTarget::Company(id),
                            range: Some(TimeRange::Between { from: b.0, to: b.1 }),
                            limit: Some(wrapt_analytics_api::JOURNEY_SESSIONS_MAX),
                            events_per_session: None,
                        },
                    )
                    .await
                    .map_err(query_error)?;
                let session_companies: BTreeSet<Uuid> =
                    raw.iter().filter_map(|s| s.company_id).collect();
                let visible = self.visible_companies(cx, &session_companies).await?;
                sessions = raw
                    .into_iter()
                    .map(|s| visitor_session(s, &visible))
                    .collect();
            }
            people = self
                .company_people(
                    cx,
                    &prop.namespace,
                    &row,
                    &sessions,
                    row.company_id.is_some(),
                )
                .await?;
        }
        let signals = self.buying_signals(cx, std::slice::from_ref(&row)).await?;
        let signal = signal_of(&signals, &row, company_ref.as_ref());
        Ok(CompanyJourney {
            detail: CompanyDetail {
                property: prop.slug,
                range: plan.range,
                row: row_of(&row, company_ref, signal),
                series,
                people,
                people_hidden: !pii,
            },
            sessions,
        })
    }

    async fn company_people(
        &self,
        cx: &Ctx,
        namespace: &str,
        row: &CompanyActivityRow,
        sessions: &[VisitorSession],
        with_sessions: bool,
    ) -> Result<Vec<CompanyPerson>, WebError> {
        if row.people_ids.is_empty() {
            return Ok(Vec::new());
        }
        let cards = self
            .deps
            .persons
            .persons(cx, namespace, &row.people_ids)
            .await
            .map_err(query_error)?;
        let mut people: Vec<CompanyPerson> = cards
            .into_iter()
            .map(|c| {
                let mine = sessions.iter().filter(|s| s.person_id == c.person_id);
                let (count, last) = mine.fold((0_u64, None::<Timestamp>), |(n, last), s| {
                    (n + 1, Some(last.map_or(s.ended_at, |l| l.max(s.ended_at))))
                });
                CompanyPerson {
                    person_id: c.person_id,
                    name: c.name,
                    email: c.email,
                    crm_person_key: c.crm_person_key,
                    sessions: with_sessions.then_some(count),
                    last_seen: if with_sessions { last } else { None },
                }
            })
            .collect();
        people.sort_by(|a, b| {
            b.last_seen
                .cmp(&a.last_seen)
                .then_with(|| a.email.cmp(&b.email))
        });
        Ok(people)
    }

    /// The person behind a visitor id and their journey, in the property's namespace (needs
    /// `dc:analytics.pii`, else `pii_required`). Sessions whose CRM company the caller cannot
    /// read are shown without it.
    ///
    /// # Errors
    /// Disabled, not found, forbidden, an invalid request or a failed read.
    pub async fn visitor(
        &self,
        cx: &Ctx,
        property: &str,
        person_id: Uuid,
        query: CompaniesQuery,
    ) -> Result<VisitorView, WebError> {
        self.gate(cx, Action::Read)?;
        if !has_pii(cx) {
            return Err(WebError::PiiRequired);
        }
        let prop = self.property(cx, property).await?;
        let cards = self
            .deps
            .persons
            .persons(cx, &prop.namespace, &[person_id])
            .await
            .map_err(query_error)?;
        let card = cards.into_iter().next().ok_or(WebError::NotFound)?;
        self.visitor_of(cx, &prop, card, query).await
    }

    /// [`Self::visitor`] for the person with this email (the `web.visitor_journey` tool).
    pub(crate) async fn visitor_by_email(
        &self,
        cx: &Ctx,
        property: &str,
        email: &str,
        query: CompaniesQuery,
    ) -> Result<VisitorView, WebError> {
        self.gate(cx, Action::Read)?;
        if !has_pii(cx) {
            return Err(WebError::PiiRequired);
        }
        let prop = self.property(cx, property).await?;
        let card = self
            .deps
            .persons
            .person_by_email(cx, &prop.namespace, email)
            .await
            .map_err(query_error)?
            .ok_or(WebError::NotFound)?;
        self.visitor_of(cx, &prop, card, query).await
    }

    async fn visitor_of(
        &self,
        cx: &Ctx,
        prop: &Prop,
        card: PersonCard,
        mut query: CompaniesQuery,
    ) -> Result<VisitorView, WebError> {
        let tz = TimeZone::get(&prop.timezone).map_err(unavailable)?;
        let today = cx.now().as_jiff().to_zoned(tz.clone()).date();
        if query.range.is_none() && query.from.is_none() && query.to.is_none() {
            query.range = Some(VISITOR_DEFAULT_RANGE.to_owned());
        }
        let plan = plan(&query, today)?;
        let b = bounds(&tz, civil(plan.range.from), civil(plan.range.to))?;
        let sessions = if self.deps.catalog_reads.store_configured() {
            self.deps
                .company_activity
                .journey(
                    cx,
                    JourneyRequest {
                        namespace: prop.namespace.clone(),
                        target: JourneyTarget::Person(card.person_id),
                        range: Some(TimeRange::Between { from: b.0, to: b.1 }),
                        limit: None,
                        events_per_session: None,
                    },
                )
                .await
                .map_err(query_error)?
        } else {
            Vec::new()
        };
        let ids: BTreeSet<Uuid> = sessions.iter().filter_map(|s| s.company_id).collect();
        let visible = self.visible_companies(cx, &ids).await?;
        let sessions: Vec<VisitorSession> = sessions
            .into_iter()
            .map(|s| visitor_session(s, &visible))
            .collect();
        let company = sessions.iter().find_map(|s| s.company.clone());
        Ok(VisitorView {
            property: prop.slug.clone(),
            range: plan.range,
            person: visitor_person(card),
            company,
            sessions,
        })
    }
}

fn signal_of(
    signals: &BTreeMap<String, BuyingSignalRef>,
    row: &CompanyActivityRow,
    company: Option<&CompanyRef>,
) -> Option<BuyingSignalRef> {
    let key = company.map_or_else(|| row.company_domain.clone(), |c| c.key.clone());
    signals.get(&key).cloned()
}

/// One entry per day of the range, zero where the company had no activity.
fn daily_series(
    rows: &[CompanyActivityRow],
    range: ReportRange,
    tz: &TimeZone,
) -> Result<Vec<CompanyDay>, WebError> {
    let _ = tz;
    let mut by_day: BTreeMap<CivilDate, (u64, u64)> = BTreeMap::new();
    for r in rows {
        let Some(day) = r.day.as_deref().and_then(|d| d.parse::<CivilDate>().ok()) else {
            continue;
        };
        let entry = by_day.entry(day).or_default();
        entry.0 += r.people;
        entry.1 += r.pageviews;
    }
    let first = civil(range.from);
    let mut out = Vec::new();
    for offset in 0..i64::from(range.days) {
        let day = first
            .checked_add(Span::new().days(offset))
            .map_err(unavailable)?;
        let (people, pageviews) = by_day.get(&day).copied().unwrap_or_default();
        out.push(CompanyDay {
            day: Date::from_jiff(day).map_err(unavailable)?,
            people,
            pageviews,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn today() -> CivilDate {
        "2026-10-27".parse().unwrap()
    }

    #[test]
    fn the_query_string_is_strict() {
        let q =
            CompaniesQuery::from_query("range=7d&crm=in&limit=20&identified_by=account").unwrap();
        assert_eq!(q.range.as_deref(), Some("7d"));
        assert_eq!(q.crm.as_deref(), Some("in"));
        assert!(CompaniesQuery::from_query("range=7d&range=30d").is_err());
        assert!(CompaniesQuery::from_query("nope=1").is_err());
    }

    #[test]
    fn the_plan_validates_filters_and_limits() {
        let ok = plan(&CompaniesQuery::default(), today()).unwrap();
        assert_eq!((ok.limit, ok.range.days), (100, 30));
        for (field, value) in [
            ("crm", "maybe"),
            ("identified_by", "guess"),
            ("limit", "0"),
            ("limit", "501"),
            ("range", "1y"),
        ] {
            let mut q = CompaniesQuery::default();
            match field {
                "crm" => q.crm = Some(value.into()),
                "identified_by" => q.identified_by = Some(value.into()),
                "limit" => q.limit = Some(value.into()),
                _ => q.range = Some(value.into()),
            }
            assert!(plan(&q, today()).is_err(), "{field}={value}");
        }
        let q = CompaniesQuery {
            limit: Some("500".into()),
            ..CompaniesQuery::default()
        };
        assert_eq!(plan(&q, today()).unwrap().limit, 500);
    }

    #[test]
    fn long_ranges_are_for_the_tools() {
        let q = CompaniesQuery {
            range: Some("365d".into()),
            ..CompaniesQuery::default()
        };
        assert!(plan(&q, today()).is_err());
        let q = CompaniesQuery {
            long_ranges: true,
            ..q
        };
        assert_eq!(plan(&q, today()).unwrap().range.days, 365);
        let q = CompaniesQuery {
            range: Some("763d".into()),
            long_ranges: true,
            ..CompaniesQuery::default()
        };
        assert!(plan(&q, today()).is_err());
    }
}
