//! [`CompanyActivity`] over the analytics service (plan DT5c D6, ADR-0066): company activity and
//! journeys computed from events and sessions at read time, with the one company resolution of
//! [`crate::company`], so a later identification, a new CRM domain or a company merge shows
//! without rewriting sessions.
//!
//! The reads are a port for `wrapt-web`, not a C3 kind: there is no REST route and no cache
//! (the CRM's company visibility cannot be applied below the caller), and they skip ClickHouse's
//! query cache too, so a new identification shows at once. They reuse the compiler's
//! helpers: the scan with its default exclusions (production only, bots and internal traffic
//! out, `denied` consent out, rows deduplicated by `uuid`), ranges of at most 25 months, and the
//! executor's pools and limits. Without a configured ClickHouse the answers are empty.
//!
//! **companies.** Only resolved rows count: a CRM company, or an unknown business domain
//! (source `identified`, no company id). People are distinct persons after the merge overrides;
//! pageviews are `$pageview` events; sessions are distinct client session ids of the rows. Rows
//! are ordered by `(day, company)`, where the company key is its id, or `~` and the domain when
//! the CRM does not hold it; a page is cut after that order, so `next` enumerates every row.
//!
//! **journey.** Sessions of one person (anonymous history merged through the overrides) or of
//! the persons who resolve to a company, newest first, with their pages and other events. Only
//! sessions with consent `granted` or `not_required` are listed (person-level use).

use std::collections::BTreeMap;

use async_trait::async_trait;
use serde::Deserialize;
use uuid::Uuid;
use wrapt_analytics_api::{
    AnalyticsError, COMPANIES_PAGE_MAX, CompaniesPageResult, CompaniesRequest, CompanyActivity,
    CompanyActivityRow, CompanySel, CompanySource, DayZone, JOURNEY_DEFAULT_DAYS,
    JOURNEY_EVENTS_MAX, JOURNEY_SESSIONS_MAX, JourneyEvent, JourneyPage, JourneyRequest,
    JourneySession, JourneyTarget, PATHS_MAX, PEOPLE_IDS_MAX, PageViews, RANGE_MAX_DAYS, SqlValue,
    TOP_PAGES_MAX, TimeRange,
};
use wrapt_core::{Ctx, FieldError, Timestamp};

use crate::company::{CompanyInputs, company_sql, free_mail_domains};
use crate::compile::sql::{Compiled, Dbs, SqlBuilder};
use crate::compile::units::{ZERO_UUID, resolved_person};
use crate::compile::{Scan, Scope, resolve_range, scan_sql_all_events};
use crate::project::ANALYTICS;
use crate::service::Service;
use crate::sessions::sql::ch_string_literal;
use crate::watermark::{PropertyInfo, all_properties_in};

const DEFAULT_TOP_PAGES: u32 = 5;
const DEFAULT_JOURNEY_SESSIONS: u32 = 50;
const DEFAULT_EVENTS_PER_SESSION: u32 = 20;
/// The most events one journey reads before they are dealt out to its sessions.
const JOURNEY_EVENT_ROWS: u32 = 50_000;
const DAY_MS: i64 = 86_400_000;

fn invalid(pointer: &str, code: &str, message: &str) -> AnalyticsError {
    AnalyticsError::Invalid(vec![FieldError::new(pointer, code, message)])
}

fn ts_ms(ms: i64) -> Timestamp {
    Timestamp::from_jiff(jiff::Timestamp::from_millisecond(ms).unwrap_or_default())
}

fn ms(ts: Timestamp) -> i64 {
    ts.as_jiff().as_millisecond()
}

/// `(from, to)` of a range, at most [`RANGE_MAX_DAYS`] long.
fn bounded_range(
    range: &TimeRange,
    now: Timestamp,
) -> Result<(Timestamp, Timestamp), AnalyticsError> {
    let (from, to) =
        resolve_range(range, now, "/range").map_err(|e| AnalyticsError::Invalid(vec![e]))?;
    if ms(to) - ms(from) > RANGE_MAX_DAYS * DAY_MS {
        return Err(invalid(
            "/range",
            "range_too_long",
            "a company read covers at most 25 months",
        ));
    }
    Ok((from, to))
}

// ---------------------------------------------------------------------------------------------
// companies.

#[derive(Debug, clickhouse::Row, Deserialize)]
struct CompanyRow {
    day: String,
    rk: String,
    ocid: String,
    ocdom: String,
    sources: Vec<String>,
    people: u64,
    pageviews: u64,
    sessions: u64,
    pm_paths: Vec<String>,
    pm_views: Vec<u64>,
    first_seen: i64,
    last_seen: i64,
    pids: Vec<String>,
}

#[derive(Debug, clickhouse::Row, Deserialize)]
struct KeyRow {
    id: String,
    company_key: String,
}

/// The decoded paging cursor: the `(day, company key)` of the last row of the previous page.
fn decode_cursor(after: &str) -> Result<(String, String), AnalyticsError> {
    after
        .split_once('|')
        .map(|(d, k)| (d.to_owned(), k.to_owned()))
        .ok_or_else(|| {
            invalid(
                "/page/after",
                "invalid_cursor",
                "the cursor is not one we issued",
            )
        })
}

fn validate_paths(
    request: &CompaniesRequest,
) -> Result<(Vec<String>, Vec<String>), AnalyticsError> {
    let mut exact = Vec::new();
    let mut prefixes = Vec::new();
    let Some(paths) = &request.paths else {
        return Ok((exact, prefixes));
    };
    if paths.is_empty() || paths.len() > PATHS_MAX {
        return Err(invalid(
            "/paths",
            "invalid_paths",
            "name 1 to 20 paths (exact or `prefix*`)",
        ));
    }
    for (i, p) in paths.iter().enumerate() {
        let bad = |message: &str| invalid(&format!("/paths/{i}"), "invalid_path", message);
        if p.0.is_empty() || p.0.len() > 512 {
            return Err(bad("a path is 1 to 512 characters"));
        }
        match p.prefix() {
            Some(prefix) if prefix.contains('*') => return Err(bad("`*` only ends a pattern")),
            Some(prefix) => prefixes.push(prefix.to_owned()),
            None if p.0.contains('*') => return Err(bad("`*` only ends a pattern")),
            None => exact.push(p.0.clone()),
        }
    }
    Ok((exact, prefixes))
}

/// The day of an event row in `tz`: `''` without `by_day`.
fn day_sql(request: &CompaniesRequest, properties: &[&PropertyInfo]) -> String {
    if !request.by_day {
        return "''".to_owned();
    }
    let utc = "toString(toDate(timestamp, 'UTC'))".to_owned();
    if request.tz == DayZone::Utc {
        return utc;
    }
    let mut arms = Vec::new();
    for p in properties {
        arms.push(format!(
            "property_id = {}, toString(toDate(timestamp, {}))",
            p.id,
            ch_string_literal(&p.timezone)
        ));
    }
    if arms.is_empty() {
        return utc;
    }
    format!("multiIf({}, {utc})", arms.join(", "))
}

/// The statement of one `companies` page.
struct CompaniesSql {
    compiled: Compiled,
    limit: usize,
}

fn compile_companies(
    request: &CompaniesRequest,
    dbs: &Dbs,
    properties: &[&PropertyInfo],
    (from, to): (Timestamp, Timestamp),
    project_keyed: bool,
) -> Result<CompaniesSql, AnalyticsError> {
    let (exact, prefixes) = validate_paths(request)?;
    if request.page.limit == 0 || request.page.limit > COMPANIES_PAGE_MAX {
        return Err(invalid(
            "/page/limit",
            "invalid_limit",
            "a page has 1 to 500 rows",
        ));
    }
    let top_pages = request.top_pages.unwrap_or(DEFAULT_TOP_PAGES);
    if top_pages > TOP_PAGES_MAX {
        return Err(invalid(
            "/top_pages",
            "invalid_top_pages",
            "a row lists at most 10 pages",
        ));
    }
    let cursor = request
        .page
        .after
        .as_deref()
        .map(decode_cursor)
        .transpose()?;

    let mut b = SqlBuilder::new();
    let mut extra = Vec::new();
    if !exact.is_empty() || !prefixes.is_empty() {
        let mut any = Vec::new();
        if !exact.is_empty() {
            any.push(format!("path IN {}", b.param(SqlValue::StringArray(exact))));
        }
        if !prefixes.is_empty() {
            any.push(format!(
                "arrayExists(x -> startsWith(path, x), {})",
                b.param(SqlValue::StringArray(prefixes))
            ));
        }
        extra.push(format!("({})", any.join(" OR ")));
    }

    // One scan per namespace: the person dictionaries are keyed by it.
    let mut namespaces: BTreeMap<&str, Vec<u16>> = BTreeMap::new();
    for p in properties {
        namespaces
            .entry(p.namespace.as_str())
            .or_default()
            .push(p.id);
    }
    let select: Vec<(String, String)> = [
        "property_id",
        "namespace",
        "uuid",
        "event",
        "timestamp",
        "path",
        "account_id",
        "consent_analytics",
        "person_id",
        "session_id",
    ]
    .iter()
    .map(|c| ((*c).to_owned(), (*c).to_owned()))
    .collect();
    let mut scans = Vec::new();
    for (namespace, ids) in &namespaces {
        let scope = Scope::series(dbs.clone(), namespace, ids.clone(), BTreeMap::new(), false);
        let scan = Scan {
            select: select.clone(),
            events: &[],
            events_pointer: String::new(),
            filters: Vec::new(),
            from: Some(from),
            to,
            extra: extra.clone(),
            joins: Vec::new(),
        };
        scans.push(format!(
            "({})",
            scan_sql_all_events(&mut b, &scope, &scan)
                .map_err(|e| AnalyticsError::Invalid(vec![e]))?
        ));
    }
    let union = scans.join(" UNION ALL ");

    let free = free_mail_domains();
    let company = company_sql(&CompanyInputs {
        dbs,
        namespace: "namespace",
        property_id: "property_id",
        person: "rp",
        account_id: "account_id",
        consent: "consent_analytics",
        free_mail: &free,
        project_keyed,
    });
    let day = day_sql(request, properties);
    let person = resolved_person(dbs, "person_id");

    // Which companies: by id (a merged id answers as its survivor) or by domain.
    let mut selection = Vec::new();
    if let Some(companies) = &request.companies {
        let survivor = |x: &str| {
            format!(
                "dictGetOrDefault('{}.company_redirects_dict', 'to_id', tuple({x}), {x})",
                dbs.dim
            )
        };
        let ids: Vec<String> = companies
            .iter()
            .filter_map(|c| match c {
                CompanySel::Id { id } => Some(id.to_string()),
                CompanySel::Domain { .. } => None,
            })
            .collect();
        let domains: Vec<String> = companies
            .iter()
            .filter_map(|c| match c {
                CompanySel::Domain { domain } => Some(domain.trim().to_lowercase()),
                CompanySel::Id { .. } => None,
            })
            .filter(|d| !d.is_empty())
            .collect();
        if !ids.is_empty() {
            selection.push(format!(
                "cid IN arrayMap(x -> {}, {})",
                survivor("x"),
                b.param(SqlValue::UuidArray(ids))
            ));
        }
        if !domains.is_empty() {
            let p = b.param(SqlValue::StringArray(domains));
            selection.push(format!("cdom IN {p}"));
            if project_keyed {
                // Per row: the domain is looked up in the row's own project (ADR-0112).
                selection.push(format!(
                    "ifNull(arrayExists(d -> cid = {}, {p}), 0)",
                    survivor(&format!(
                        "dictGetOrDefault('{}.company_domains_by_project_dict', 'company_id', tuple({}, d), {ZERO_UUID})",
                        dbs.dim,
                        crate::company::property_project_sql(&dbs.dim, "property_id")
                    ))
                ));
            } else {
                // Isolation off: the workspace-wide dictionary, as before projects.
                selection.push(format!(
                    "cid IN arrayMap(d -> {}, {p})",
                    survivor(&format!(
                        "dictGetOrDefault('{}.company_domains_dict', 'company_id', tuple(d), {ZERO_UUID})",
                        dbs.dim
                    ))
                ));
            }
        }
        if selection.is_empty() {
            return Err(invalid(
                "/companies",
                "invalid_companies",
                "name at least one company by id or domain",
            ));
        }
    }
    let mut wheres = vec!["(cid IS NOT NULL OR cdom != '')".to_owned()];
    if !selection.is_empty() {
        wheres.push(format!("({})", selection.join(" OR ")));
    }
    if let Some(source) = request.identified_by {
        wheres.push(format!("csrc = '{}'", source.as_str()));
    }

    let mut having = Vec::new();
    if let Some(n) = request.min_people {
        having.push(format!(
            "people >= {}",
            b.param(SqlValue::UInt64(u64::from(n)))
        ));
    }
    if let Some(n) = request.min_pageviews {
        having.push(format!(
            "pageviews >= {}",
            b.param(SqlValue::UInt64(u64::from(n)))
        ));
    }
    if let Some((d, k)) = cursor {
        having.push(format!(
            "(d, rk) > ({}, {})",
            b.param(SqlValue::String(d)),
            b.param(SqlValue::String(k))
        ));
    }
    let having = if having.is_empty() {
        String::new()
    } else {
        format!(" HAVING {}", having.join(" AND "))
    };
    let pids = if request.include_people {
        format!("arrayMap(x -> toString(x), arraySort(groupUniqArray({PEOPLE_IDS_MAX})(rp)))")
    } else {
        "CAST([], 'Array(String)')".to_owned()
    };
    let limit = request.page.limit as usize;
    let sql = format!(
        "WITH ev AS ({union}), \
         r AS (SELECT ev.*, {person} AS rp, {day} AS d FROM ev), \
         c AS (SELECT r.*, {cid} AS cid, {csrc} AS csrc, {cdom} AS cdom FROM r), \
         k AS (SELECT c.*, if(cid IS NULL, concat('~', cdom), toString(assumeNotNull(cid))) AS rk FROM c \
               WHERE {wheres}) \
         SELECT d AS day, rk, ifNull(toString(any(cid)), '') AS ocid, \
                argMin(cdom, tuple(cdom = '', cdom)) AS ocdom, \
                arraySort(groupUniqArray(csrc)) AS sources, \
                toUInt64(uniqExact(rp)) AS people, \
                toUInt64(countIf(event = '$pageview')) AS pageviews, \
                toUInt64(uniqExactIf(session_id, session_id != '')) AS sessions, \
                tupleElement(sumMapIf([path], [toUInt64(1)], event = '$pageview'), 1) AS pm_paths, \
                tupleElement(sumMapIf([path], [toUInt64(1)], event = '$pageview'), 2) AS pm_views, \
                toInt64(toUnixTimestamp64Milli(min(timestamp))) AS first_seen, \
                toInt64(toUnixTimestamp64Milli(max(timestamp))) AS last_seen, \
                {pids} AS pids \
         FROM k GROUP BY d, rk{having} ORDER BY d, rk LIMIT {fetch}",
        cid = company.company_id,
        csrc = company.company_source,
        cdom = company.company_domain,
        wheres = wheres.join(" AND "),
        fetch = limit + 1,
    );
    Ok(CompaniesSql {
        compiled: b.finish_with(sql),
        limit,
    })
}

fn shape_companies(
    rows: Vec<CompanyRow>,
    limit: usize,
    keys: &BTreeMap<String, String>,
    by_day: bool,
    top_pages: usize,
) -> CompaniesPageResult {
    let more = rows.len() > limit;
    let page: Vec<CompanyRow> = rows.into_iter().take(limit).collect();
    let next = if more {
        page.last().map(|r| format!("{}|{}", r.day, r.rk))
    } else {
        None
    };
    let rows = page
        .into_iter()
        .map(|r| {
            let company_id = r.ocid.parse::<Uuid>().ok();
            let mut pages: Vec<PageViews> = r
                .pm_paths
                .into_iter()
                .zip(r.pm_views)
                .map(|(path, views)| PageViews { path, views })
                .collect();
            pages.sort_by(|a, b| b.views.cmp(&a.views).then_with(|| a.path.cmp(&b.path)));
            pages.truncate(top_pages);
            let mut sources: Vec<CompanySource> = r
                .sources
                .iter()
                .filter_map(|s| CompanySource::parse(s))
                .collect();
            sources.sort();
            CompanyActivityRow {
                company_id,
                company_key: keys.get(&r.ocid).cloned(),
                company_domain: r.ocdom,
                day: by_day.then_some(r.day),
                sources,
                people: r.people,
                pageviews: r.pageviews,
                sessions: r.sessions,
                top_pages: pages,
                first_seen: ts_ms(r.first_seen),
                last_seen: ts_ms(r.last_seen),
                people_ids: r.pids.iter().filter_map(|s| s.parse().ok()).collect(),
            }
        })
        .collect();
    CompaniesPageResult { rows, next }
}

// ---------------------------------------------------------------------------------------------
// journey.

#[derive(Debug, clickhouse::Row, Deserialize)]
struct JourneySessionRow {
    session_key: String,
    property_id: u16,
    started: i64,
    ended: i64,
    rps: String,
    channel: String,
    utm_source: String,
    utm_medium: String,
    utm_campaign: String,
    referrer_domain: String,
    click_id_type: String,
    entry_path: String,
    pageviews: u32,
    goals: Vec<String>,
    scid: String,
    scsrc: String,
}

#[derive(Debug, clickhouse::Row, Deserialize)]
struct JourneyEventRow {
    rps: String,
    property_id: u16,
    event: String,
    at: i64,
    path: String,
    /// The edge's session id; empty for a cookieless event (its session key is derived).
    session_id: String,
}

struct JourneySql {
    compiled: Compiled,
}

fn journey_sessions_sql(
    request: &JourneyRequest,
    dbs: &Dbs,
    property_ids: &[u16],
    (from, to): (Timestamp, Timestamp),
    limit: u32,
    project_keyed: bool,
) -> JourneySql {
    let mut b = SqlBuilder::new();
    let ids = b.param(SqlValue::UInt16Array(property_ids.to_vec()));
    let ns = b.param(SqlValue::String(request.namespace.clone()));
    let lo = b.param(SqlValue::DateTime64(ms(from)));
    let hi = b.param(SqlValue::DateTime64(ms(to)));
    let person = resolved_person(dbs, "person_id");
    let free = free_mail_domains();
    let company = company_sql(&CompanyInputs {
        dbs,
        namespace: "namespace",
        property_id: "property_id",
        person: "rp",
        account_id: "account_id",
        consent: "consent_analytics",
        free_mail: &free,
        project_keyed,
    });
    let target = match request.target {
        JourneyTarget::Person(p) => {
            let t = b.param(SqlValue::String(p.to_string()));
            let resolved = resolved_person(dbs, &format!("toUUID({t})"));
            format!("rp = {resolved}")
        }
        JourneyTarget::Company(c) => {
            let t = b.param(SqlValue::String(c.to_string()));
            let survivor = format!(
                "dictGetOrDefault('{d}.company_redirects_dict', 'to_id', tuple(toUUID({t})), toUUID({t}))",
                d = dbs.dim
            );
            format!("cid = {survivor}")
        }
    };
    let sql = format!(
        "WITH s0 AS (SELECT *, {person} AS rp FROM {a}.sessions FINAL \
           WHERE is_deleted = 0 AND is_bot = 0 AND is_internal = 0 \
           AND consent_analytics IN ('not_required', 'granted') \
           AND property_id IN {ids} AND namespace = {ns} AND start >= {lo} AND start < {hi} \
           AND key_date >= toDate({lo}) - 2 AND key_date <= toDate({hi}) + 1), \
         s1 AS (SELECT s0.*, {cid} AS cid, {csrc} AS csrc FROM s0) \
         SELECT session_key, property_id, toInt64(toUnixTimestamp64Milli(start)) AS started, \
                toInt64(toUnixTimestamp64Milli(`end`)) AS ended, toString(rp) AS rps, \
                toString(channel) AS channel, toString(utm_source) AS utm_source, \
                toString(utm_medium) AS utm_medium, utm_campaign, \
                toString(referrer_domain) AS referrer_domain, \
                toString(click_id_type) AS click_id_type, entry_path, \
                toUInt32(pageviews) AS pageviews, CAST(goals, 'Array(String)') AS goals, \
                ifNull(toString(company_id), '') AS scid, toString(company_source) AS scsrc \
         FROM s1 WHERE {target} ORDER BY start DESC, session_key DESC LIMIT {limit}",
        a = dbs.analytics,
        cid = company.company_id,
        csrc = company.company_source,
    );
    JourneySql {
        compiled: b.finish_with(sql),
    }
}

fn journey_events_sql(
    request: &JourneyRequest,
    dbs: &Dbs,
    property_ids: &[u16],
    persons: &[String],
    (lo_ms, hi_ms): (i64, i64),
) -> Compiled {
    let mut b = SqlBuilder::new();
    let ids = b.param(SqlValue::UInt16Array(property_ids.to_vec()));
    let ns = b.param(SqlValue::String(request.namespace.clone()));
    let lo = b.param(SqlValue::DateTime64(lo_ms));
    let hi = b.param(SqlValue::DateTime64(hi_ms));
    let list = b.param(SqlValue::UuidArray(persons.to_vec()));
    let person = resolved_person(dbs, "person_id");
    let sql = format!(
        "SELECT toString(rp) AS rps, property_id, event, \
                toInt64(toUnixTimestamp64Milli(timestamp)) AS at, path, session_id \
           FROM (SELECT *, {person} AS rp FROM {a}.events \
                  WHERE property_id IN {ids} AND namespace = {ns} AND environment = 'production' \
                    AND is_bot = 0 AND is_internal = 0 \
                    AND consent_analytics IN ('not_required', 'granted') \
                    AND timestamp >= {lo} AND timestamp <= {hi}) \
          WHERE rp IN {list} \
          ORDER BY timestamp, uuid LIMIT 1 BY uuid LIMIT {JOURNEY_EVENT_ROWS}",
        a = dbs.analytics,
    );
    b.finish_with(sql)
}

// ---------------------------------------------------------------------------------------------
// The port.

impl Service {
    /// The properties a read may name, with their slugs checked.
    async fn read_properties(&self, cx: &Ctx) -> Result<Vec<PropertyInfo>, AnalyticsError> {
        let mut tx = self.begin(cx).await?;
        all_properties_in(&mut tx, &Service::read_term(cx, ANALYTICS)).await
    }
}

#[async_trait]
impl CompanyActivity for Service {
    async fn companies(
        &self,
        cx: &Ctx,
        request: CompaniesRequest,
    ) -> Result<CompaniesPageResult, AnalyticsError> {
        self.may_ad_hoc(cx)?;
        if request.include_people {
            self.pii(cx)?;
        }
        let range = bounded_range(&request.range, cx.now())?;
        let all = self.read_properties(cx).await?;
        let chosen: Vec<&PropertyInfo> = if request.properties.is_empty() {
            all.iter().collect()
        } else {
            let mut chosen = Vec::new();
            for (i, slug) in request.properties.iter().enumerate() {
                let Some(p) = all.iter().find(|p| &p.slug == slug) else {
                    return Err(invalid(
                        &format!("/properties/{i}"),
                        "unknown_property",
                        "no property has that slug",
                    ));
                };
                if !chosen.iter().any(|c: &&PropertyInfo| c.id == p.id) {
                    chosen.push(p);
                }
            }
            chosen
        };
        let empty = CompaniesPageResult {
            rows: Vec::new(),
            next: None,
        };
        let Some(handle) = self.exec.clickhouse() else {
            return Ok(empty);
        };
        if chosen.is_empty() {
            return Ok(empty);
        }
        let dbs = Dbs::from_handle(handle).map_err(|e| AnalyticsError::Invalid(vec![e]))?;
        let sql = compile_companies(
            &request,
            &dbs,
            &chosen,
            range,
            crate::project::isolation_on(&self.deps.settings),
        )?;
        let caller = self.exec.caller(cx);
        let out = self
            .rows_fresh::<CompanyRow>(caller, "company_activity", &sql.compiled)
            .await?;

        // CRM keys of the companies on the page (the latest version, not deleted).
        let ids: Vec<String> = out
            .rows
            .iter()
            .take(sql.limit)
            .map(|r| r.ocid.clone())
            .filter(|c| !c.is_empty())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        let mut keys = BTreeMap::new();
        if !ids.is_empty() {
            let mut b = SqlBuilder::new();
            let list = b.param(SqlValue::UuidArray(ids));
            let compiled = b.finish_with(format!(
                "SELECT toString(company_id) AS id, company_key \
                   FROM {}.crm_companies FINAL WHERE is_deleted = 0 AND company_id IN {list}",
                dbs.dim
            ));
            let found = self
                .rows_fresh::<KeyRow>(caller, "company_activity_keys", &compiled)
                .await?;
            for r in found.rows {
                keys.insert(r.id, r.company_key);
            }
        }
        Ok(shape_companies(
            out.rows,
            sql.limit,
            &keys,
            request.by_day,
            request.top_pages.unwrap_or(DEFAULT_TOP_PAGES) as usize,
        ))
    }

    async fn journey(
        &self,
        cx: &Ctx,
        request: JourneyRequest,
    ) -> Result<Vec<JourneySession>, AnalyticsError> {
        self.may_ad_hoc(cx)?;
        self.pii(cx)?;
        let limit = request.limit.unwrap_or(DEFAULT_JOURNEY_SESSIONS);
        if limit == 0 || limit > JOURNEY_SESSIONS_MAX {
            return Err(invalid(
                "/limit",
                "invalid_limit",
                "a journey has 1 to 100 sessions",
            ));
        }
        let per_session = request
            .events_per_session
            .unwrap_or(DEFAULT_EVENTS_PER_SESSION);
        if per_session == 0 || per_session > JOURNEY_EVENTS_MAX {
            return Err(invalid(
                "/events_per_session",
                "invalid_limit",
                "a session lists 1 to 50 pages and 1 to 50 other events",
            ));
        }
        let default_range = TimeRange::Last {
            last: format!("{JOURNEY_DEFAULT_DAYS}d")
                .parse()
                .map_err(|_| AnalyticsError::Internal)?,
        };
        let range = bounded_range(request.range.as_ref().unwrap_or(&default_range), cx.now())?;
        let all = self.read_properties(cx).await?;
        let own: Vec<&PropertyInfo> = all
            .iter()
            .filter(|p| p.namespace == request.namespace)
            .collect();
        if own.is_empty() {
            return Err(invalid(
                "/namespace",
                "unknown_namespace",
                "no property has that namespace",
            ));
        }
        let Some(handle) = self.exec.clickhouse() else {
            return Ok(Vec::new());
        };
        let dbs = Dbs::from_handle(handle).map_err(|e| AnalyticsError::Invalid(vec![e]))?;
        let ids: Vec<u16> = own.iter().map(|p| p.id).collect();
        let caller = self.exec.caller(cx);
        let sessions_sql = journey_sessions_sql(
            &request,
            &dbs,
            &ids,
            range,
            limit,
            crate::project::isolation_on(&self.deps.settings),
        );
        let sessions = self
            .rows_fresh::<JourneySessionRow>(caller, "journey_sessions", &sessions_sql.compiled)
            .await?
            .rows;
        if sessions.is_empty() {
            return Ok(Vec::new());
        }

        let persons: Vec<String> = sessions
            .iter()
            .map(|s| s.rps.clone())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        let lo = sessions.iter().map(|s| s.started).min().unwrap_or(0);
        let hi = sessions.iter().map(|s| s.ended).max().unwrap_or(0);
        let events_sql = journey_events_sql(&request, &dbs, &ids, &persons, (lo, hi));
        let events = self
            .rows_fresh::<JourneyEventRow>(caller, "journey_events", &events_sql)
            .await?
            .rows;

        let slug_of = |id: u16| {
            own.iter()
                .find(|p| p.id == id)
                .map(|p| p.slug.clone())
                .unwrap_or_default()
        };
        let cap = per_session as usize;
        let out = sessions
            .into_iter()
            .map(|s| {
                let mut pages = Vec::new();
                let mut others = Vec::new();
                for e in events.iter().filter(|e| {
                    e.rps == s.rps
                        && e.property_id == s.property_id
                        && e.at >= s.started
                        && e.at <= s.ended
                        // A cookie session's key is the event's session id: two devices of
                        // one person overlap in time but never share events (M4). A cookieless
                        // event has no id; its session is the time window.
                        && (e.session_id.is_empty() || e.session_id == s.session_key)
                }) {
                    if e.event == "$pageview" {
                        if pages.len() < cap {
                            pages.push(JourneyPage {
                                path: e.path.clone(),
                                at: ts_ms(e.at),
                            });
                        }
                    } else if others.len() < cap {
                        others.push(JourneyEvent {
                            event: e.event.clone(),
                            at: ts_ms(e.at),
                            path: e.path.clone(),
                        });
                    }
                }
                JourneySession {
                    property: slug_of(s.property_id),
                    session_key: s.session_key,
                    started_at: ts_ms(s.started),
                    ended_at: ts_ms(s.ended),
                    person_id: s.rps.parse().unwrap_or_default(),
                    channel: s.channel,
                    utm_source: s.utm_source,
                    utm_medium: s.utm_medium,
                    utm_campaign: s.utm_campaign,
                    referrer_domain: s.referrer_domain,
                    click_id_type: s.click_id_type,
                    entry_path: s.entry_path,
                    pageviews: s.pageviews,
                    goals: s.goals,
                    company_id: s.scid.parse().ok(),
                    company_source: s.scsrc,
                    pages,
                    events: others,
                }
            })
            .collect();
        Ok(out)
    }
}

/// The company activity port over the analytics handles, for the composition root.
#[must_use]
pub fn company_activity(
    deps: crate::service::AnalyticsDeps,
) -> std::sync::Arc<dyn CompanyActivity> {
    std::sync::Arc::new(crate::service::service(deps))
}

#[cfg(test)]
mod tests {
    use super::*;
    use wrapt_analytics_api::{CompaniesPage, PathPattern};

    fn request() -> CompaniesRequest {
        CompaniesRequest {
            properties: Vec::new(),
            range: TimeRange::Last {
                last: "30d".parse().unwrap(),
            },
            by_day: false,
            tz: DayZone::Property,
            companies: None,
            paths: None,
            identified_by: None,
            min_people: None,
            min_pageviews: None,
            include_people: false,
            top_pages: None,
            page: CompaniesPage::default(),
        }
    }

    fn property(id: u16, ns: &str, tz: &str) -> PropertyInfo {
        PropertyInfo {
            id,
            slug: format!("p{id}"),
            namespace: ns.to_owned(),
            timezone: tz.to_owned(),
            created_at: ts_ms(0),
        }
    }

    fn compile(r: &CompaniesRequest) -> Result<CompaniesSql, AnalyticsError> {
        let dbs = Dbs::new("a_db", "d_db").unwrap();
        let props = [property(1, "ns", "Asia/Tokyo"), property(2, "ns2", "UTC")];
        let refs: Vec<&PropertyInfo> = props.iter().collect();
        compile_companies(r, &dbs, &refs, (ts_ms(0), ts_ms(DAY_MS)), true)
    }

    #[test]
    fn limits_paths_and_cursors_are_checked() {
        let mut r = request();
        r.page.limit = 501;
        assert!(compile(&r).is_err());
        r.page.limit = 0;
        assert!(compile(&r).is_err());
        let mut r = request();
        r.top_pages = Some(11);
        assert!(compile(&r).is_err());
        let mut r = request();
        r.paths = Some((0..21).map(|i| PathPattern(format!("/p{i}"))).collect());
        assert!(compile(&r).is_err());
        r.paths = Some(vec![PathPattern("/a*b".into())]);
        assert!(compile(&r).is_err());
        let mut r = request();
        r.page.after = Some("no-separator".into());
        assert!(compile(&r).is_err());
    }

    #[test]
    fn there_is_one_scan_per_namespace_and_days_follow_the_property_zone() {
        let mut r = request();
        r.by_day = true;
        let sql = compile(&r).unwrap().compiled.sql;
        assert_eq!(sql.matches("UNION ALL").count(), 1);
        assert!(sql.contains("toDate(timestamp, 'Asia/Tokyo')"));
        r.tz = DayZone::Utc;
        let sql = compile(&r).unwrap().compiled.sql;
        assert!(!sql.contains("Asia/Tokyo"));
    }

    #[test]
    fn the_range_is_at_most_twenty_five_months() {
        let now = ts_ms(1_800_000_000_000);
        let long = TimeRange::Between {
            from: ts_ms(0),
            to: ts_ms(800 * DAY_MS),
        };
        assert!(bounded_range(&long, now).is_err());
        let ok = TimeRange::Between {
            from: ts_ms(0),
            to: ts_ms(700 * DAY_MS),
        };
        assert!(bounded_range(&ok, now).is_ok());
    }
}
