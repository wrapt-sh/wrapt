//! The `google_ad_report_day` stream (CM6b D3 to D7).
//!
//! One incremental poll (every five minutes, per connection; no backfill and no reconcile:
//! Campaigns owns the windows):
//!
//! 1. **Discovery**, once per UTC day: one `AdReportRun` item of kind `discovery` per advertiser
//!    account ([`crate::discovery`]), bound to its own `google_ad_account`. The resting cursor
//!    holds the day it ran and how each account is reached (the manager, when through one).
//! 2. `AdImportDirectory::plan`: the runs Campaigns wants now. An empty plan costs no call.
//! 3. For each request: the account-confirmation read of `customer` (currency, time zone), then
//!    the window as consecutive date chunks of at most [`CHUNK_DAYS`] days. One chunk is one
//!    `searchStream` per report (campaign totals always, ad groups only with `adset_level`), parsed
//!    completely before any of its items is emitted. Resumption is by whole chunks, never by row
//!    position, so a result set that changes or reorders between two polls cannot lose a day.
//! 4. The completion item, only after the last chunk: `levels` explicit, `complete` and
//!    `access_confirmed` true. No reach is ever read (Google reach is out of scope).
//!
//! Errors (D7): a dead token fails every requested run with `token_invalid` and is an
//! `InvalidGrant`; an account Google refuses ends that run as `account_unavailable`; a Cloud
//! project or daily quota problem ends it as `needs_setup`; a throttle is a `RateLimited` (rows
//! already emitted are kept) and is reported as `throttled`; a schema error is reported for that
//! run and the others continue.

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
    AdAccountFactV1, AdObjectKind, AdReportDayV1, AdReportRunV1, AdRunKind, AdRunOutcome,
    AdRunRequest, FailureKind,
};
use wrapt_integrations_api::sdk::{
    Budget, ConnCtx, ConnectorError, NormalizedItem, SyncMode, SyncPage, SyncSource,
};

use crate::client::{ApiError, Via};
use crate::config::GoogleAdsConfig;
use crate::connector::{GoogleAdsConnector, PROVIDER_ID, bad_config};
use crate::discovery::{Progress, discover_step};
use crate::{gaql, money};

/// The stream's name.
pub const STREAM: &str = "google_ad_report_day";
/// The platform tag on every item.
pub const PLATFORM: &str = "google";
/// The most days one chunk (one `searchStream` per report) covers.
pub const CHUNK_DAYS: i64 = 10;
/// How often the core polls the stream.
const POLL_EVERY: Duration = Duration::from_secs(300);

/// The resting cursor between polls, and where a run that did not finish stands. Nothing in it is
/// a secret: it holds ids, dates and the manager id, never a token.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Cursor {
    v: u32,
    /// The UTC day discovery last ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    discovery_day: Option<String>,
    /// How each advertiser account is reached (`None`: directly), as discovery found it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    routes: BTreeMap<String, Option<String>>,
    /// The run being read, when a poll stopped before its last chunk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    run: Option<RunState>,
    /// Discovery in progress: the calls completed so far today (resumed, never repeated).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    discovery: Option<Progress>,
    /// Google's `retryDelay` after a throttle that came with chunks already emitted: no call is
    /// made before this time (epoch milliseconds).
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

/// Where the read of one run stands.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct RunState {
    run_id: Uuid,
    account: String,
    /// The version of the run's items: the start of its first poll.
    started_ms: i64,
    #[serde(default)]
    account_read: bool,
    #[serde(default)]
    currency: Option<String>,
    #[serde(default)]
    timezone: Option<String>,
    /// The manager (`login-customer-id`) the reads of this account go through.
    #[serde(default)]
    login: Option<String>,
    /// The first day of the next chunk to read (`None`: the window's start).
    #[serde(default)]
    next: Option<String>,
    /// Every chunk was read.
    #[serde(default)]
    chunks_done: bool,
    /// The object ids seen in the chunks read so far.
    #[serde(default)]
    objects: BTreeSet<String>,
    /// Whether the run reads ad groups, fixed when the run starts: the config may change between
    /// two polls, but the chunks already read cannot be given ad-group rows afterwards.
    #[serde(default)]
    adset: bool,
}

impl RunState {
    fn new(req: &AdRunRequest, started_ms: i64, adset: bool) -> Self {
        Self {
            run_id: req.run_id,
            account: req.platform_account_id.clone(),
            started_ms,
            account_read: false,
            currency: None,
            timezone: None,
            login: None,
            next: None,
            chunks_done: false,
            objects: BTreeSet::new(),
            adset,
        }
    }
}

fn day_of(now: Timestamp) -> String {
    now.as_jiff()
        .to_zoned(jiff::tz::TimeZone::UTC)
        .date()
        .to_string()
}

/// `d` plus `days` days, `None` past the supported range.
fn plus_days(d: Date, days: i64) -> Option<Date> {
    let moved = d.as_jiff().checked_add(jiff::Span::new().days(days)).ok()?;
    Date::from_jiff(moved).ok()
}

/// The pages and time one poll may still spend (the framework's [`Budget`]).
struct Spend {
    left: u32,
    deadline: Timestamp,
    clock: Arc<dyn Clock>,
}

impl Spend {
    /// Takes one provider call; false when the call budget or the deadline is used up.
    fn take(&mut self) -> bool {
        if self.left == 0 || self.clock.now().as_jiff() >= self.deadline.as_jiff() {
            return false;
        }
        self.left -= 1;
        true
    }

    /// Notes calls made beyond the one [`Self::take`] admitted (a chunk is never split).
    fn note(&mut self, calls: u32) {
        self.left = self.left.saturating_sub(calls);
    }
}

/// How far a step of a run got.
enum Step {
    /// The run's completion item was emitted.
    Done,
    /// The budget ran out: the state says where to continue.
    Yield,
}

fn schema(message: &str) -> ApiError {
    ApiError::Schema(message.to_owned())
}

fn text<'v>(row: &'v Value, group: &str, key: &str) -> Option<&'v str> {
    row.get(group)?.get(key)?.as_str().filter(|s| !s.is_empty())
}

/// A whole-number metric (an int64 is a string in JSON); absent is zero.
fn count(row: &Value, key: &str) -> Result<i64, ApiError> {
    match row.get("metrics").and_then(|m| m.get(key)) {
        None | Some(Value::Null) => Ok(0),
        Some(Value::String(s)) => s
            .parse::<i64>()
            .map_err(|_| schema("a metric is not a whole number")),
        Some(Value::Number(n)) => n
            .as_i64()
            .ok_or_else(|| schema("a metric is not a whole number")),
        Some(_) => Err(schema("a metric has an unexpected type")),
    }
}

/// One parsed report row.
struct DayRow {
    name: String,
    parent: Option<String>,
    amount_minor: i64,
    impressions: i64,
    clicks: i64,
    utm: Vec<String>,
}

/// Parses every row of one report of the chunk `from..=to`. The whole body is checked here,
/// before any item is emitted. A repeated `(object, day)` keeps the last row.
fn parse_report(
    rows: &[Value],
    adset: bool,
    currency: &str,
    from: Date,
    to: Date,
) -> Result<BTreeMap<(String, Date), DayRow>, ApiError> {
    let (group, name_key) = if adset {
        ("adGroup", "name")
    } else {
        ("campaign", "name")
    };
    let mut out = BTreeMap::new();
    for row in rows {
        let object = text(row, group, "id").ok_or_else(|| schema("a row has no object id"))?;
        let date: Date = text(row, "segments", "date")
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| schema("a row has no valid date"))?;
        if date < from || date > to {
            return Err(schema("a row is outside the chunk that was asked for"));
        }
        let amount_minor = row
            .get("metrics")
            .and_then(|m| m.get("costMicros"))
            .map_or(Some(0), |v| money::cost_micros_to_minor(v, currency))
            .ok_or_else(|| schema("a row has no readable cost"))?;
        let utm = if adset {
            gaql::utm_campaign_values(text(row, group, "trackingUrlTemplate"), None)
        } else {
            gaql::utm_campaign_values(
                text(row, group, "trackingUrlTemplate"),
                text(row, group, "finalUrlSuffix"),
            )
        };
        out.insert(
            (object.to_owned(), date),
            DayRow {
                name: text(row, group, name_key).unwrap_or_default().to_owned(),
                parent: adset
                    .then(|| text(row, "campaign", "id").map(str::to_owned))
                    .flatten(),
                amount_minor,
                impressions: count(row, "impressions")?,
                clicks: count(row, "clicks")?,
                utm,
            },
        );
    }
    Ok(out)
}

/// The `login-customer-id` values to try for `account`, in order: the configured manager; else the
/// route discovery found; else the one connect stored; else direct, then each known manager.
fn logins(
    config: &GoogleAdsConfig,
    routes: &BTreeMap<String, Option<String>>,
    metadata: &Value,
    account: &str,
) -> Vec<Option<String>> {
    if let Some(login) = &config.login_customer_id {
        return vec![Some(login.clone())];
    }
    if let Some(route) = routes.get(account) {
        return vec![route.clone()];
    }
    let stored: Vec<(&str, Option<&str>)> = metadata
        .get("accounts")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|a| {
                    Some((
                        a.get("id")?.as_str()?,
                        a.get("via_manager").and_then(Value::as_str),
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    if let Some((_, via)) = stored.iter().find(|(id, _)| *id == account) {
        return vec![via.map(str::to_owned)];
    }
    let mut out: Vec<Option<String>> = vec![None];
    let managers = routes
        .values()
        .flatten()
        .map(String::as_str)
        .chain(stored.iter().filter_map(|(_, via)| *via));
    for manager in managers {
        if !out.iter().any(|o| o.as_deref() == Some(manager)) {
            out.push(Some(manager.to_owned()));
        }
    }
    out
}

impl GoogleAdsConnector {
    fn system_cx(&self) -> Ctx {
        Ctx::system("integrations.google_ads", self.clock.clone())
    }

    async fn report(&self, run_id: Uuid, kind: FailureKind, detail: &str) {
        let cx = self.system_cx();
        if let Err(error) = self
            .ads
            .get()
            .report_failure(&cx, run_id, kind, detail)
            .await
        {
            tracing::warn!(%error, "could not report a failure to Campaigns");
        }
    }

    /// Reports `token_invalid` for every run in `requests` (nothing token-like in the detail).
    async fn fail_token(&self, requests: &[AdRunRequest]) {
        for r in requests {
            self.report(
                r.run_id,
                FailureKind::TokenInvalid,
                "Google rejected the credentials: enter a new refresh token for Google Ads",
            )
            .await;
        }
    }

    async fn plan(&self, sys: &Ctx, cx: &ConnCtx) -> Result<Vec<AdRunRequest>, ConnectorError> {
        self.ads
            .get()
            .plan(sys, PROVIDER_ID, cx.connection.id)
            .await
            .map_err(|e| ConnectorError::Transient(format!("the import plan failed: {e}")))
    }

    /// Account discovery: one item per advertiser account, each bound to its own account.
    /// `Ok(None)` when the budget ran out: the progress is in `state` and the next poll
    /// continues with the next call.
    async fn discovery(
        &self,
        via: Via<'_>,
        cx: &ConnCtx,
        state: &mut Cursor,
        started_ms: i64,
        spend: &mut Spend,
    ) -> Result<Option<Vec<NormalizedItem>>, ApiError> {
        let mut progress = state.discovery.take().unwrap_or_default();
        let outcome = discover_step(&self.client, via, &mut progress, || spend.take()).await;
        match outcome {
            Ok(Some(found)) => {
                state.routes = found
                    .accounts
                    .iter()
                    .map(|a| (a.id.clone(), a.via_manager.clone()))
                    .collect();
                Ok(Some(
                    found
                        .accounts
                        .iter()
                        .map(|a| {
                            NormalizedItem::ad_report_run(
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
                                    accounts: vec![AdAccountFactV1 {
                                        platform_account_id: a.id.clone(),
                                        name: a.name.clone(),
                                        currency: a.currency.clone(),
                                        timezone: a.time_zone.clone(),
                                        status: "active".to_owned(),
                                    }],
                                    token_expires_at: None,
                                },
                                started_ms,
                            )
                        })
                        .collect(),
                ))
            }
            Ok(None) => {
                state.discovery = Some(progress);
                Ok(None)
            }
            Err(e) => {
                // A throttle keeps the work done; any other error ends this discovery.
                if matches!(e, ApiError::Throttled(_)) {
                    state.discovery = Some(progress);
                }
                Err(e)
            }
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
        let ok = matches!(outcome, AdRunOutcome::Ok);
        let mut levels = vec![AdObjectKind::Campaign];
        if st.adset {
            levels.push(AdObjectKind::Adset);
        }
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
                levels,
                currency: st.currency.clone().filter(|_| ok),
                timezone: st.timezone.clone().filter(|_| ok),
                // Google reach is not read: the list is always empty.
                reach: Vec::new(),
                accounts: Vec::new(),
                token_expires_at: None,
            },
            st.started_ms,
        )
    }

    /// The account-confirmation read: currency and time zone, and the manager that reaches the
    /// account. `Unavailable` when no candidate manager may read it.
    async fn confirm_account(
        &self,
        via: Via<'_>,
        cx: &ConnCtx,
        config: &GoogleAdsConfig,
        routes: &BTreeMap<String, Option<String>>,
        st: &mut RunState,
        spend: &mut Spend,
    ) -> Result<Step, ApiError> {
        if !spend.take() {
            return Ok(Step::Yield);
        }
        let candidates = logins(config, routes, &cx.connection.metadata, &st.account);
        let mut found = None;
        for (i, login) in candidates.iter().enumerate() {
            if i > 0 {
                spend.note(1);
            }
            let mut reader = self.client.reader(Via {
                login_customer_id: login.as_deref(),
                ..via
            });
            match reader
                .search_stream(&st.account, gaql::customer_facts())
                .await
            {
                Ok(rows) => {
                    found = Some((login.clone(), rows));
                    break;
                }
                Err(ApiError::Unavailable) => {}
                Err(other) => return Err(other),
            }
        }
        let Some((login, rows)) = found else {
            return Err(ApiError::Unavailable);
        };
        let row = rows
            .first()
            .ok_or_else(|| schema("the customer read answered no row"))?;
        st.currency = Some(
            text(row, "customer", "currencyCode")
                .ok_or_else(|| schema("the customer has no currency"))?
                .to_owned(),
        );
        st.timezone = Some(
            text(row, "customer", "timeZone")
                .ok_or_else(|| schema("the customer has no time zone"))?
                .to_owned(),
        );
        st.login = login;
        st.account_read = true;
        Ok(Step::Done)
    }

    /// Reads as much of one run as the budget allows, a whole chunk at a time, emitting the day
    /// items of every chunk read and, after the last chunk, the completion item. `st` and `out`
    /// change together after each chunk, so an error leaves them consistent.
    #[allow(clippy::too_many_arguments)]
    async fn advance(
        &self,
        via: Via<'_>,
        cx: &ConnCtx,
        req: &AdRunRequest,
        config: &GoogleAdsConfig,
        routes: &BTreeMap<String, Option<String>>,
        st: &mut RunState,
        spend: &mut Spend,
        out: &mut Vec<NormalizedItem>,
    ) -> Result<Step, ApiError> {
        if !st.account_read
            && matches!(
                self.confirm_account(via, cx, config, routes, st, spend)
                    .await?,
                Step::Yield
            )
        {
            return Ok(Step::Yield);
        }
        let currency = st.currency.clone().unwrap_or_default();
        while !st.chunks_done {
            let start = st
                .next
                .as_deref()
                .and_then(|s| s.parse::<Date>().ok())
                .map_or(req.window_from, |d| d.max(req.window_from));
            if start > req.window_to {
                st.chunks_done = true;
                break;
            }
            if !spend.take() {
                return Ok(Step::Yield);
            }
            let end =
                plus_days(start, CHUNK_DAYS - 1).map_or(req.window_to, |e| e.min(req.window_to));
            let mut reader = self.client.reader(Via {
                login_customer_id: st.login.as_deref(),
                ..via
            });
            let (a, b) = (start.to_string(), end.to_string());
            let campaign_query =
                gaql::campaign_report(&a, &b).map_err(|e| schema(&e.to_string()))?;
            let rows = reader.search_stream(&st.account, &campaign_query).await?;
            let campaigns = parse_report(&rows, false, &currency, start, end)?;
            let adgroups = if st.adset {
                spend.note(1);
                let query = gaql::ad_group_report(&a, &b).map_err(|e| schema(&e.to_string()))?;
                let rows = reader.search_stream(&st.account, &query).await?;
                parse_report(&rows, true, &currency, start, end)?
            } else {
                BTreeMap::new()
            };
            // The whole chunk parsed: now it is emitted.
            for (adset, rows) in [(false, campaigns), (true, adgroups)] {
                for ((object, date), row) in rows {
                    st.objects.insert(object.clone());
                    out.push(NormalizedItem::ad_report_day(
                        AdReportDayV1 {
                            platform: PLATFORM.to_owned(),
                            ad_account_id: st.account.clone(),
                            object_kind: if adset {
                                AdObjectKind::Adset
                            } else {
                                AdObjectKind::Campaign
                            },
                            object_id: object,
                            object_name: row.name,
                            parent_object_id: row.parent,
                            date,
                            amount_minor: row.amount_minor,
                            currency: currency.clone(),
                            impressions: row.impressions,
                            clicks: row.clicks,
                            utm_values: row.utm,
                            run_id: req.run_id,
                        },
                        st.started_ms,
                    ));
                }
            }
            match plus_days(end, 1).filter(|n| end < req.window_to && *n <= req.window_to) {
                Some(n) => st.next = Some(n.to_string()),
                None => st.chunks_done = true,
            }
        }
        out.push(Self::completion(cx, req, st, AdRunOutcome::Ok, true, true));
        Ok(Step::Done)
    }
}

#[async_trait]
impl SyncSource for GoogleAdsConnector {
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
                message: format!("Google Ads has no stream `{stream}`"),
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
        let config = GoogleAdsConfig::parse(&cx.connection.config).map_err(bad_config)?;
        if let Some(until) = state.retry_not_before_ms {
            if cx.now.as_jiff().as_millisecond() < until {
                // Google said to wait: the core's own short retry must not hit it again.
                return Ok(SyncPage {
                    items: Vec::new(),
                    cursor,
                    done: false,
                });
            }
            state.retry_not_before_ms = None;
        }
        let key = Self::gate_key(cx);
        let via = Via::of(&self.base, cx, &key, config.login_customer_id.as_deref());
        let started_ms = cx.now.as_jiff().as_millisecond();
        let today = day_of(cx.now);
        let sys = self.system_cx();
        let mut spend = Spend {
            left: budget.max_pages,
            deadline: budget.deadline,
            clock: self.clock.clone(),
        };
        let mut items: Vec<NormalizedItem> = Vec::new();

        if state.discovery_day.as_deref() != Some(today.as_str()) {
            match self
                .discovery(via, cx, &mut state, started_ms, &mut spend)
                .await
            {
                Ok(Some(found)) => {
                    items.extend(found);
                    state.discovery_day = Some(today);
                }
                // The budget is used up: the next poll continues with the next call.
                Ok(None) => {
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
                // The project needs a step at Google: the runs say so; retry discovery tomorrow.
                Err(ApiError::NeedsSetup(_) | ApiError::Unavailable) => {
                    state.discovery_day = Some(today);
                }
                Err(ApiError::Throttled(delay)) => {
                    for r in self.plan(&sys, cx).await.unwrap_or_default() {
                        self.report(
                            r.run_id,
                            FailureKind::Throttled,
                            "Google throttled the API: the run will be retried",
                        )
                        .await;
                    }
                    // The calls done are in the cursor; nothing is called before the delay.
                    let wait = i64::try_from(delay.as_millis()).unwrap_or(i64::MAX);
                    state.retry_not_before_ms = Some(started_ms.saturating_add(wait));
                    return Ok(SyncPage {
                        items,
                        cursor: state.to_value(),
                        done: false,
                    });
                }
                Err(e) => return Err(e.into()),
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
            .collect();
        ordered.sort_by_key(|r| resumed.as_ref().is_none_or(|s| s.run_id != r.run_id));
        let routes = state.routes.clone();
        let mut finished = true;
        for req in ordered {
            let mark = items.len();
            let mut run = match resumed.take() {
                Some(r) if r.run_id == req.run_id => r,
                other => {
                    resumed = other;
                    RunState::new(req, started_ms, config.adset_level)
                }
            };
            let step = self
                .advance(
                    via, cx, req, &config, &routes, &mut run, &mut spend, &mut items,
                )
                .await;
            match step {
                Ok(Step::Done) => state.done.push(req.run_id),
                Ok(Step::Yield) => {
                    state.run = Some(run);
                    finished = false;
                    break;
                }
                // The account refuses: that run's completion item, nothing authoritative.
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
                    tracing::warn!(run = %req.run_id, "Google Ads answered in an unexpected shape");
                    items.truncate(mark);
                    self.report(req.run_id, FailureKind::SchemaError, &detail)
                        .await;
                    state.done.push(req.run_id);
                }
                Err(other) => {
                    let error = ConnectorError::from(other);
                    if matches!(error, ConnectorError::RateLimited { .. }) {
                        self.report(
                            req.run_id,
                            FailureKind::Throttled,
                            "Google throttled the API: the run will be retried",
                        )
                        .await;
                    }
                    if items.is_empty() {
                        return Err(error);
                    }
                    // Chunks already read are kept: they are emitted now and the run resumes
                    // after them, once Google's delay has passed.
                    if let ConnectorError::RateLimited { retry_after } = &error {
                        let wait = i64::try_from(retry_after.as_millis()).unwrap_or(i64::MAX);
                        state.retry_not_before_ms = Some(started_ms.saturating_add(wait));
                    }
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
