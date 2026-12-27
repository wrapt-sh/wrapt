//! The `linkedin_ad_report_day` stream (CM6c, ADR-0108 sections 1, 2, 3, 5, 6).
//!
//! One incremental poll (every five minutes, per connection; there is no backfill and no
//! reconcile: Campaigns owns the windows):
//!
//! 1. **Discovery**, once per UTC day: the ad accounts the token sees (id, name, currency,
//!    status) and the token's expiry, as one `AdReportRun` item of kind `discovery` per account.
//!    It spends the poll's budget like any read and resumes at the saved page token; each page's
//!    accounts are emitted as the page is read.
//!    The resting cursor holds the day it ran.
//! 2. `AdImportDirectory::plan`: the runs Campaigns wants now. Only accounts Campaigns switched on
//!    appear; an account that is not in the plan is never read. An empty plan costs no HTTP call.
//! 3. For each request, exactly its window for that account:
//!    * the account itself (`GET /rest/adAccounts/{id}`: currency, status; the "access
//!      confirmed" read);
//!    * the campaign names (`adCampaigns?q=search`, paged by `pageToken`);
//!    * `adAnalytics` (`pivot=CAMPAIGN`, `timeGranularity=DAILY`, the `accounts` facet) in chunks
//!      of at most 31 days; the answer is not paged and holds at most 15,000 elements, so a chunk
//!      that reaches the cap makes the run `partial`;
//!    * reach, one call per requested object (`timeGranularity=ALL`, at most the latest 92
//!      days, only when the window starts inside the 180-day daily retention); reach is never
//!      summed;
//!    * day items tagged with the run id as chunks complete, then one completion item that says
//!      `complete` only when every call was read to its end and `access_confirmed` only when the
//!      account read succeeded in this run, so an empty result alone is never authoritative.
//!
//! Errors: a second 401 fails every requested run with `TokenInvalid` and is an `InvalidGrant`;
//! throttling is a `RateLimited` (the runs stay requested, nothing is reported); a 403 or 404 on
//! the account read ends that account's run with an `account_unavailable` completion item, a 403
//! after it with `needs_setup`, and the other accounts continue; a schema error is reported for
//! that run and the others continue. `utm_values` stay empty (the campaign object has no
//! tracking-URL field); the core falls back to the naming rule.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::time::{Clock, Date, Timestamp};
use wrapt_integrations_api::ads::{
    AdAccountFactV1, AdObjectKind, AdReachWindowV1, AdReportDayV1, AdReportRunV1, AdRunKind,
    AdRunOutcome, AdRunRequest, FailureKind,
};
use wrapt_integrations_api::sdk::{
    Budget, ConnCtx, ConnectorError, NormalizedItem, SyncMode, SyncPage, SyncSource,
};

use crate::api::{
    ANALYTICS_CAP, ApiError, Query, Reader, Via, account_urn, campaign_id_of_urn, campaign_urn,
    chunks, clamp_reach, date_of, date_range, element_text, elements_of, normalise_status,
    reach_in_retention, rest_url,
};
use crate::config::LinkedinConfig;
use crate::connector::{LinkedinAdsConnector, PROVIDER_ID, accounts_page, bad_config, page_of};
use crate::money::parse_minor;

/// The stream name.
pub const STREAM: &str = "linkedin_ad_report_day";
/// The platform tag on every item.
pub const PLATFORM: &str = "linkedin";
/// The time zone of every LinkedIn day (the API does not expose the account's).
pub const TIMEZONE: &str = "UTC";
/// How often the core polls the stream.
const POLL_EVERY: Duration = Duration::from_secs(300);
/// Entities a page of accounts or campaigns holds (LinkedIn's maximum).
const PAGE_SIZE: u32 = 1000;
/// The most name pages one run follows (100,000 campaigns); more is `partial`.
const MAX_NAME_PAGES: usize = 100;
/// The most account pages discovery follows.
const MAX_ACCOUNT_PAGES: usize = 50;
/// The most reach reads of one run.
const MAX_REACH_READS: usize = 500;
/// The statuses a campaign search must name (LinkedIn returns none without a criterion).
pub const CAMPAIGN_SEARCH: &str = "(status:(values:List(ACTIVE,PAUSED,ARCHIVED,COMPLETED,CANCELED,DRAFT,PENDING_DELETION,REMOVED)))";
/// The metrics of a daily read.
pub const DAILY_FIELDS: &str = "dateRange,pivotValues,costInLocalCurrency,impressions,clicks";
/// The metrics of a reach read.
pub const REACH_FIELDS: &str = "dateRange,pivotValues,approximateMemberReach";

/// The resting cursor between runs of the stream, and where a read that did not finish stopped.
/// Nothing in it is a secret.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Cursor {
    v: u32,
    /// The UTC day discovery last ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    discovery_day: Option<String>,
    /// Discovery that a poll left half read: the next account page and the token expiry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    discovery: Option<DiscoveryState>,
    /// The run being read, when a poll stopped before its last step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    run: Option<RunState>,
    /// A throttle after items were emitted: no request is made before this time (milliseconds
    /// since the epoch, by the connector's clock), so LinkedIn's `Retry-After` outlives the
    /// poll that saw it. Not a secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retry_not_before_ms: Option<i64>,
    /// Runs whose completion this sync run already emitted (the plan lists a run until Campaigns
    /// has handled its completion item).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    done: Vec<Uuid>,
}

impl Cursor {
    fn read(value: Option<&Value>) -> Self {
        value
            .and_then(|v| serde_json::from_value::<Self>(v.clone()).ok())
            .filter(|c| c.v == 1)
            .unwrap_or_default()
    }

    fn to_value(&self) -> Option<Value> {
        serde_json::to_value(self).ok()
    }
}

/// Where the day's account discovery stands. The accounts of every page read so far were already
/// emitted; only the next page token and the token expiry are kept. Nothing in it is a secret.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct DiscoveryState {
    /// The expiry for the discovery items has been looked up.
    #[serde(default)]
    expiry_read: bool,
    #[serde(default)]
    expiry: Option<Timestamp>,
    /// The next page of the account listing.
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    pages: usize,
}

/// Where the read of one run stands.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct RunState {
    run_id: Uuid,
    account: String,
    /// The version of the run's day items: the start of its first poll.
    started_ms: i64,
    #[serde(default)]
    account_read: bool,
    #[serde(default)]
    currency: Option<String>,
    /// The campaign names read so far and the next page of the listing.
    #[serde(default)]
    names_done: bool,
    #[serde(default)]
    names_token: Option<String>,
    #[serde(default)]
    names_pages: usize,
    #[serde(default)]
    names: BTreeMap<String, String>,
    /// The next daily chunk to read (an index into the window's chunks).
    #[serde(default)]
    chunk: usize,
    /// Every call was read to its end (no chunk reached the 15,000 cap, no name page cap).
    #[serde(default = "yes")]
    complete: bool,
    /// The day items emitted so far.
    #[serde(default)]
    rows_emitted: u64,
    #[serde(default)]
    objects: BTreeSet<String>,
    #[serde(default)]
    reach_next: usize,
    #[serde(default)]
    reach: Vec<AdReachWindowV1>,
}

fn yes() -> bool {
    true
}

impl RunState {
    fn new(req: &AdRunRequest, started_ms: i64) -> Self {
        Self {
            run_id: req.run_id,
            account: req.platform_account_id.clone(),
            started_ms,
            account_read: false,
            currency: None,
            names_done: false,
            names_token: None,
            names_pages: 0,
            names: BTreeMap::new(),
            chunk: 0,
            complete: true,
            rows_emitted: 0,
            objects: BTreeSet::new(),
            reach_next: 0,
            reach: Vec::new(),
        }
    }
}

fn utc_date(now: Timestamp) -> Date {
    Date::from_jiff(now.as_jiff().to_zoned(jiff::tz::TimeZone::UTC).date()).unwrap_or(Date::MIN)
}

/// The pages and time one poll may still spend (the framework's [`Budget`]).
struct Spend {
    left: u32,
    deadline: Timestamp,
    clock: Arc<dyn Clock>,
}

impl Spend {
    /// Takes one provider call; false when the page budget or the deadline is used up.
    fn take(&mut self) -> bool {
        if self.left == 0 || self.clock.now().as_jiff() >= self.deadline.as_jiff() {
            return false;
        }
        self.left -= 1;
        true
    }
}

/// How far a step of a run got.
enum Step {
    /// The run's completion item was emitted.
    Done,
    /// The budget ran out: the state says where to continue.
    Yield,
}

/// After the account read worked, a refusal is a missing product or permission, not a missing
/// account.
fn after_read(error: ApiError) -> ApiError {
    match error {
        ApiError::Unavailable => ApiError::NeedsSetup(
            "LinkedIn refused the reporting read: the app needs the Advertising API product with \
             r_ads_reporting"
                .to_owned(),
        ),
        other => other,
    }
}

impl LinkedinAdsConnector {
    fn system_cx(&self) -> Ctx {
        Ctx::system("integrations.linkedin_ads", self.clock.clone())
    }

    /// Reports `TokenInvalid` for every run in `requests` (nothing token-like in the detail).
    async fn fail_token(&self, requests: &[AdRunRequest]) {
        let cx = self.system_cx();
        let ads = self.ads.get();
        for r in requests {
            if let Err(error) = ads
                .report_failure(
                    &cx,
                    r.run_id,
                    FailureKind::TokenInvalid,
                    "LinkedIn rejected the access token: reconnect LinkedIn Ads",
                )
                .await
            {
                tracing::warn!(%error, "could not report a token failure to Campaigns");
            }
        }
    }

    async fn fail_schema(&self, run_id: Uuid, detail: &str) {
        let cx = self.system_cx();
        if let Err(error) = self
            .ads
            .get()
            .report_failure(&cx, run_id, FailureKind::SchemaError, detail)
            .await
        {
            tracing::warn!(%error, "could not report a schema failure to Campaigns");
        }
    }

    async fn plan(&self, sys: &Ctx, cx: &ConnCtx) -> Result<Vec<AdRunRequest>, ConnectorError> {
        self.ads
            .get()
            .plan(sys, PROVIDER_ID, cx.connection.id)
            .await
            .map_err(|e| ConnectorError::Transient(format!("the import plan failed: {e}")))
    }

    /// The token's expiry for the discovery items: LinkedIn's own answer when the server holds
    /// the app credentials (a failure there is not fatal), else what the connection stored.
    async fn token_expiry(&self, cx: &ConnCtx) -> Option<Timestamp> {
        if self.settings.client().is_some() {
            let token = cx.tokens.access_token().await.ok()?;
            match self.introspect(&token, &*cx.gate, cx.now).await {
                Ok(Some(expires)) => return Some(expires),
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(?error, "LinkedIn token introspection failed");
                }
            }
        }
        cx.connection
            .metadata
            .get("access_expires_at")
            .and_then(Value::as_str)
            .and_then(|s| s.parse().ok())
    }

    /// Account discovery: one item per account, each bound to its own ad account so the core
    /// stamps it with the projects that bind it (ADR-0112). It spends the poll's budget like any
    /// read (an expired budget makes no request) and emits each page's accounts as soon as the
    /// page is read; `disc` says where to resume. Returns whether the listing was read to its end.
    async fn discovery(
        &self,
        reader: &mut Reader<'_>,
        cx: &ConnCtx,
        config: &LinkedinConfig,
        disc: &mut DiscoveryState,
        budget: &mut Spend,
        out: &mut Vec<NormalizedItem>,
    ) -> Result<bool, ApiError> {
        let started_ms = cx.now.as_jiff().as_millisecond();
        if !disc.expiry_read {
            // LinkedIn's introspection is a provider call; the stored expiry costs none.
            if self.settings.client().is_some() && !budget.take() {
                return Ok(false);
            }
            disc.expiry = self.token_expiry(cx).await;
            disc.expiry_read = true;
        }
        while disc.pages < MAX_ACCOUNT_PAGES {
            if !budget.take() {
                return Ok(false);
            }
            let (rows, next) = accounts_page(reader, PAGE_SIZE, disc.token.as_deref()).await?;
            let mut found = Vec::new();
            for row in &rows {
                let Some(id) = element_text(row, "id") else {
                    return Err(ApiError::Schema("an ad account has no id".to_owned()));
                };
                if !config.allows(&id) {
                    continue;
                }
                let fact = AdAccountFactV1 {
                    platform_account_id: id,
                    name: element_text(row, "name").unwrap_or_default(),
                    currency: element_text(row, "currency").unwrap_or_default(),
                    timezone: TIMEZONE.to_owned(),
                    status: normalise_status(&element_text(row, "status").unwrap_or_default())
                        .to_owned(),
                };
                found.push(NormalizedItem::ad_report_run(
                    AdReportRunV1 {
                        run_id: Uuid::now_v7(),
                        kind: AdRunKind::Discovery,
                        platform: PLATFORM.to_owned(),
                        connection_id: cx.connection.id.as_uuid(),
                        ad_account_id: None,
                        window_from: None,
                        window_to: None,
                        outcome: AdRunOutcome::Ok,
                        complete: true,
                        access_confirmed: true,
                        object_ids: Vec::new(),
                        levels: Vec::new(),
                        currency: None,
                        timezone: None,
                        reach: Vec::new(),
                        accounts: vec![fact],
                        token_expires_at: disc.expiry,
                    },
                    started_ms,
                ));
            }
            // The page's accounts and the position move together.
            out.extend(found);
            disc.pages += 1;
            disc.token = next;
            if disc.token.is_none() {
                return Ok(true);
            }
        }
        Ok(true)
    }

    /// Keeps a throttle's delay in the cursor so the next polls wait it out without a request.
    fn note_throttle(&self, state: &mut Cursor, error: &ConnectorError) {
        if let ConnectorError::RateLimited { retry_after } = error {
            let wait = i64::try_from(retry_after.as_millis()).unwrap_or(i64::MAX);
            state.retry_not_before_ms = Some(
                self.clock
                    .now()
                    .as_jiff()
                    .as_millisecond()
                    .saturating_add(wait),
            );
        }
    }

    /// The completion item of a run.
    fn completion(
        cx: &ConnCtx,
        req: &AdRunRequest,
        st: &RunState,
        outcome: AdRunOutcome,
        complete: bool,
        confirmed: bool,
    ) -> NormalizedItem {
        let ok = matches!(outcome, AdRunOutcome::Ok | AdRunOutcome::Partial);
        NormalizedItem::ad_report_run(
            AdReportRunV1 {
                run_id: req.run_id,
                kind: AdRunKind::Report,
                platform: PLATFORM.to_owned(),
                connection_id: cx.connection.id.as_uuid(),
                ad_account_id: Some(st.account.clone()),
                window_from: Some(req.window_from),
                window_to: Some(req.window_to),
                outcome,
                complete,
                access_confirmed: confirmed,
                object_ids: if ok {
                    st.objects.iter().cloned().collect()
                } else {
                    Vec::new()
                },
                levels: vec![AdObjectKind::Campaign],
                currency: st.currency.clone().filter(|_| ok),
                timezone: ok.then(|| TIMEZONE.to_owned()),
                reach: if ok { st.reach.clone() } else { Vec::new() },
                accounts: Vec::new(),
                token_expires_at: None,
            },
            st.started_ms,
        )
    }

    /// Reads as much of one run as the budget allows, emitting the day items of every chunk it
    /// reads and, after the last step, the completion item. An error leaves `st` and `out`
    /// consistent with each other (they change together after each call).
    async fn advance(
        &self,
        reader: &mut Reader<'_>,
        cx: &ConnCtx,
        req: &AdRunRequest,
        st: &mut RunState,
        budget: &mut Spend,
        out: &mut Vec<NormalizedItem>,
    ) -> Result<Step, ApiError> {
        let base = reader.base().clone();

        // 1. The account itself: currency, and the proof that access works.
        if !st.account_read {
            if !budget.take() {
                return Ok(Step::Yield);
            }
            let row = reader
                .get(rest_url(&base, &["adAccounts", &st.account], &Query::new()))
                .await?;
            st.currency =
                Some(element_text(&row, "currency").ok_or_else(|| {
                    ApiError::Schema("the ad account has no currency".to_owned())
                })?);
            st.account_read = true;
        }
        let currency = st.currency.clone().unwrap_or_default();

        // 2. The campaign names, page by page.
        while !st.names_done {
            if !budget.take() {
                return Ok(Step::Yield);
            }
            let mut query = Query::new()
                .raw("q", "search")
                .raw("search", CAMPAIGN_SEARCH)
                .raw("pageSize", &PAGE_SIZE.to_string());
            if let Some(token) = &st.names_token {
                query = query.encoded("pageToken", token);
            }
            let body = reader
                .get(rest_url(
                    &base,
                    &["adAccounts", &st.account, "adCampaigns"],
                    &query,
                ))
                .await
                .map_err(after_read)?;
            let (rows, next) = page_of(&body)?;
            for row in &rows {
                if let (Some(id), Some(name)) = (element_text(row, "id"), element_text(row, "name"))
                {
                    st.names.insert(id, name);
                }
            }
            st.names_pages += 1;
            match next {
                Some(token) if st.names_pages < MAX_NAME_PAGES => st.names_token = Some(token),
                other => {
                    st.complete &= other.is_none();
                    st.names_done = true;
                    st.names_token = None;
                }
            }
        }

        // 3. Daily rows, chunk by chunk; a chunk's days are emitted as soon as it is read.
        let windows = chunks(req.window_from, req.window_to);
        while let Some(&(from, to)) = windows.get(st.chunk) {
            if !budget.take() {
                return Ok(Step::Yield);
            }
            let query = Query::new()
                .raw("q", "analytics")
                .raw("pivot", "CAMPAIGN")
                .raw("timeGranularity", "DAILY")
                .raw("dateRange", &date_range(from, to))
                .raw(
                    "accounts",
                    &format!("List({})", crate::api::encode(&account_urn(&st.account))),
                )
                .raw("fields", DAILY_FIELDS);
            let body = reader
                .get(rest_url(&base, &["adAnalytics"], &query))
                .await
                .map_err(after_read)?;
            let elements = elements_of(&body)?;
            let mut rows = Vec::with_capacity(elements.len());
            for element in elements {
                rows.push(parse_row(element, &currency, &st.names)?);
            }
            let capped = elements.len() >= ANALYTICS_CAP;
            for row in rows {
                st.objects.insert(row.object_id.clone());
                st.rows_emitted += 1;
                out.push(NormalizedItem::ad_report_day(
                    AdReportDayV1 {
                        platform: PLATFORM.to_owned(),
                        ad_account_id: st.account.clone(),
                        object_kind: AdObjectKind::Campaign,
                        object_id: row.object_id,
                        object_name: row.name,
                        parent_object_id: None,
                        date: row.date,
                        amount_minor: row.amount_minor,
                        currency: currency.clone(),
                        impressions: row.impressions,
                        clicks: row.clicks,
                        utm_values: Vec::new(),
                        run_id: req.run_id,
                    },
                    st.started_ms,
                ));
            }
            st.complete &= !capped;
            st.chunk += 1;
        }

        // 4. Reach, separately and never summed.
        let today = utc_date(cx.now);
        while st.reach_next < req.want_reach.len().min(MAX_REACH_READS) {
            let want = &req.want_reach[st.reach_next];
            let (from, to) = clamp_reach(want.from, want.to);
            // Older than the daily retention LinkedIn would round the window to month
            // boundaries: no reach is stored (unavailable), spend is unaffected.
            if want.from > want.to || !reach_in_retention(from, today) {
                st.reach_next += 1;
                continue;
            }
            if !budget.take() {
                return Ok(Step::Yield);
            }
            let query = Query::new()
                .raw("q", "analytics")
                .raw("pivot", "CAMPAIGN")
                .raw("timeGranularity", "ALL")
                .raw("dateRange", &date_range(from, to))
                .raw(
                    "campaigns",
                    &format!(
                        "List({})",
                        crate::api::encode(&campaign_urn(&want.object_id))
                    ),
                )
                .raw("fields", REACH_FIELDS);
            let body = reader
                .get(rest_url(&base, &["adAnalytics"], &query))
                .await
                .map_err(after_read)?;
            if let Some(n) = reach_of(elements_of(&body)?, &want.object_id, from, to) {
                st.reach.push(AdReachWindowV1 {
                    object_id: want.object_id.clone(),
                    from,
                    to,
                    reach: n,
                    approximate: true,
                });
            }
            st.reach_next += 1;
        }

        // 5. The completion: authoritative only when every call was read to its end.
        let outcome = if st.complete {
            AdRunOutcome::Ok
        } else {
            AdRunOutcome::Partial
        };
        out.push(Self::completion(cx, req, st, outcome, st.complete, true));
        Ok(Step::Done)
    }
}

/// The reach figure of `object` when the answer's `dateRange` is the one asked for; any other
/// range is discarded (LinkedIn rounds ranges it cannot serve exactly).
fn reach_of(elements: &[Value], object: &str, from: Date, to: Date) -> Option<i64> {
    elements.iter().find_map(|e| {
        let pivot = e.get("pivotValues")?.as_array()?.first()?.as_str()?;
        if campaign_id_of_urn(pivot)? != object {
            return None;
        }
        let range = e.get("dateRange")?;
        if date_of(range.get("start")?)? != from || date_of(range.get("end")?)? != to {
            return None;
        }
        e.get("approximateMemberReach")?.as_i64()
    })
}

#[derive(Debug, Clone)]
struct DayRow {
    object_id: String,
    name: String,
    date: Date,
    amount_minor: i64,
    impressions: i64,
    clicks: i64,
}

fn count(row: &Value, key: &str) -> Result<i64, ApiError> {
    match row.get(key) {
        None | Some(Value::Null) => Ok(0),
        Some(Value::Number(n)) => n
            .as_i64()
            .ok_or_else(|| ApiError::Schema(format!("`{key}` is not a whole number"))),
        Some(Value::String(s)) => s
            .parse::<i64>()
            .map_err(|_| ApiError::Schema(format!("`{key}` is not a whole number"))),
        Some(_) => Err(ApiError::Schema(format!("`{key}` has an unexpected type"))),
    }
}

fn parse_row(
    row: &Value,
    currency: &str,
    names: &BTreeMap<String, String>,
) -> Result<DayRow, ApiError> {
    let schema = |m: &str| ApiError::Schema(m.to_owned());
    let urn = row
        .get("pivotValues")
        .and_then(Value::as_array)
        .and_then(|v| v.first())
        .and_then(Value::as_str)
        .ok_or_else(|| schema("an analytics row has no campaign"))?;
    let object_id = campaign_id_of_urn(urn)
        .ok_or_else(|| schema("an analytics row has an unusable campaign"))?
        .to_owned();
    let date = row
        .pointer("/dateRange/start")
        .and_then(date_of)
        .ok_or_else(|| schema("an analytics row has no valid date"))?;
    let amount_minor = row
        .get("costInLocalCurrency")
        .and_then(Value::as_str)
        .and_then(|s| parse_minor(s, currency))
        .ok_or_else(|| schema("an analytics row has no readable cost"))?;
    Ok(DayRow {
        name: names
            .get(&object_id)
            .cloned()
            .unwrap_or_else(|| object_id.clone()),
        object_id,
        date,
        amount_minor,
        impressions: count(row, "impressions")?,
        clicks: count(row, "clicks")?,
    })
}

#[async_trait]
impl SyncSource for LinkedinAdsConnector {
    async fn sync(
        &self,
        cx: &ConnCtx,
        stream: &str,
        mode: SyncMode,
        cursor: Option<Value>,
        budget: Budget,
    ) -> Result<SyncPage, ConnectorError> {
        if stream != STREAM {
            return Err(ConnectorError::Permanent {
                code: "unknown_stream".to_owned(),
                message: format!("LinkedIn Ads has no stream `{stream}`"),
            });
        }
        let mut state = Cursor::read(cursor.as_ref());
        state.v = 1;
        // Campaigns owns the windows: nothing is backfilled or reconciled by the core.
        if mode != SyncMode::Incremental {
            return Ok(SyncPage {
                items: Vec::new(),
                cursor,
                done: true,
            });
        }
        // A throttle seen by an earlier poll: wait it out without a request.
        if let Some(until) = state.retry_not_before_ms {
            if self.clock.now().as_jiff().as_millisecond() < until {
                return Ok(SyncPage {
                    items: Vec::new(),
                    cursor: state.to_value(),
                    done: false,
                });
            }
            state.retry_not_before_ms = None;
        }
        let config = LinkedinConfig::parse(&cx.connection.config)
            .or_else(|_| LinkedinConfig::parse(&Value::Object(serde_json::Map::new())))
            .map_err(bad_config)?;
        let key = Self::gate_key(cx);
        let mut reader = self.client.reader(Via::of(self.base(), cx, &key));
        let started_ms = cx.now.as_jiff().as_millisecond();
        let today = utc_date(cx.now).to_string();
        let sys = self.system_cx();
        let mut spend = Spend {
            left: budget.max_pages,
            deadline: budget.deadline,
            clock: self.clock.clone(),
        };
        let mut items: Vec<NormalizedItem> = Vec::new();

        if state.discovery_day.as_deref() != Some(today.as_str()) {
            let mut disc = state.discovery.take().unwrap_or_default();
            let step = self
                .discovery(&mut reader, cx, &config, &mut disc, &mut spend, &mut items)
                .await;
            match step {
                Ok(true) => state.discovery_day = Some(today),
                Ok(false) => {
                    // The budget ran out: the next poll continues at the saved page.
                    state.discovery = Some(disc);
                    return Ok(SyncPage {
                        items,
                        cursor: state.to_value(),
                        done: false,
                    });
                }
                Err(ApiError::TokenInvalid) => {
                    let wanted = self.plan(&sys, cx).await.unwrap_or_default();
                    self.fail_token(&wanted).await;
                    return Err(ApiError::TokenInvalid.into());
                }
                Err(e) => {
                    let error = ConnectorError::from(e);
                    if items.is_empty() {
                        return Err(error);
                    }
                    // Pages already read are kept; discovery resumes after them.
                    self.note_throttle(&mut state, &error);
                    state.discovery = Some(disc);
                    return Ok(SyncPage {
                        items,
                        cursor: state.to_value(),
                        done: false,
                    });
                }
            }
        }

        let requests = self.plan(&sys, cx).await?;
        // The run a previous poll left half read goes first, when Campaigns still wants it.
        let mut resumed = state
            .run
            .take()
            .filter(|r| requests.iter().any(|q| q.run_id == r.run_id));
        let mut ordered: Vec<&AdRunRequest> = requests
            .iter()
            .filter(|r| !state.done.contains(&r.run_id))
            .filter(|r| config.allows(&r.platform_account_id))
            .collect();
        ordered.sort_by_key(|r| resumed.as_ref().is_none_or(|s| s.run_id != r.run_id));
        let mut finished = true;
        for req in ordered {
            let mark = items.len();
            let mut run = match resumed.take() {
                Some(r) if r.run_id == req.run_id => r,
                other => {
                    resumed = other;
                    RunState::new(req, started_ms)
                }
            };
            let step = self
                .advance(&mut reader, cx, req, &mut run, &mut spend, &mut items)
                .await;
            match step {
                Ok(Step::Done) => state.done.push(req.run_id),
                Ok(Step::Yield) => {
                    state.run = Some(run);
                    finished = false;
                    break;
                }
                // The account refuses: that account's completion item, nothing authoritative.
                Err(e @ (ApiError::Unavailable | ApiError::NeedsSetup(_))) => {
                    items.truncate(mark);
                    let outcome = if matches!(e, ApiError::Unavailable) {
                        AdRunOutcome::AccountUnavailable
                    } else {
                        AdRunOutcome::NeedsSetup
                    };
                    items.push(Self::completion(
                        cx,
                        req,
                        &run,
                        outcome,
                        false,
                        run.account_read,
                    ));
                    state.done.push(req.run_id);
                }
                Err(ApiError::TokenInvalid) => {
                    self.fail_token(&requests).await;
                    return Err(ApiError::TokenInvalid.into());
                }
                Err(ApiError::Schema(detail)) => {
                    tracing::warn!(run = %req.run_id, "LinkedIn answered in an unexpected shape");
                    items.truncate(mark);
                    self.fail_schema(req.run_id, &detail).await;
                    state.done.push(req.run_id);
                }
                Err(other) => {
                    let error = ConnectorError::from(other);
                    if items.is_empty() {
                        return Err(error);
                    }
                    // Chunks already read are kept: they are emitted now and the run resumes
                    // after them. A throttle keeps its delay in the cursor: the next polls make
                    // no request until it has passed.
                    self.note_throttle(&mut state, &error);
                    state.run = Some(run);
                    finished = false;
                    break;
                }
            }
        }
        if finished {
            state.done.clear();
        }
        Ok(SyncPage {
            items,
            cursor: state.to_value(),
            done: finished,
        })
    }

    fn poll_every(&self, stream: &str) -> Option<Duration> {
        (stream == STREAM).then_some(POLL_EVERY)
    }
}
