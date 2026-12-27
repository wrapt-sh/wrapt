//! The `meta_ad_report_day` stream (CM6a D3, D7, D9).
//!
//! One incremental poll (every five minutes, per connection; there is no backfill and no
//! reconcile: Campaigns owns the windows):
//!
//! 1. **Discovery**, once per UTC day: the ad accounts the token sees (id, name, currency,
//!    timezone, status) and the token's expiry from `debug_token`, as an `AdReportRun` item of
//!    kind `discovery`. The resting cursor holds the day it ran.
//! 2. `AdImportDirectory::plan`: the runs Campaigns wants now. Only accounts Campaigns switched on
//!    appear; an account that is not in the plan is never read. An empty plan costs no HTTP call.
//! 3. For each request, exactly its window for that account:
//!    * the account itself (currency, timezone; this is the "access confirmed" read);
//!    * `insights?level=campaign&time_increment=1` for the window (ad-set level too when the
//!      connection's `adset_level` is on), following `paging.next`. Windows are at most 90 days
//!      (the monthly re-read), which Graph serves synchronously by paging; the async report form
//!      is not used;
//!    * the ads' `creative{url_tags}`, read only, for the `utm_campaign` values of each object;
//!    * reach, one call per requested object over the whole window and **without**
//!      `time_increment`; reach is never summed;
//!    * day items tagged with the run id, then one completion item that says `complete` only when
//!      every page was read and `access_confirmed` only when the account read succeeded in this
//!      run, so an empty result alone is never authoritative.
//!
//! Errors: `190` fails every requested run with `TokenInvalid` and is an `InvalidGrant`;
//! throttling is a `RateLimited` (the runs stay requested, nothing is reported); an inaccessible
//! account or a development-mode app ends that account's run with an `account_unavailable` or
//! `needs_setup` completion item and the other accounts continue; a schema error is reported for
//! that run and the others continue.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::form_urlencoded;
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

use crate::config::{MetaConfig, bare_account_id};
use crate::connector::{MetaAdsConnector, bad_config, list_accounts};
use crate::graph::{ApiError, Reader, Via, url as graph_url};
use crate::money::parse_minor;

/// The stream name.
pub const STREAM: &str = "meta_ad_report_day";
/// The platform tag on every item.
pub const PLATFORM: &str = "meta";
/// How often the core polls the stream.
const POLL_EVERY: Duration = Duration::from_secs(300);
/// Insights rows per page.
const PAGE_LIMIT: &str = "500";
/// The most insights pages one read follows (250,000 rows); more is `partial`.
const MAX_INSIGHT_PAGES: usize = 500;
/// The most pages of ads read for `url_tags` (a cap on a nicety, never on completeness).
const MAX_AD_PAGES: usize = 100;
/// The most reach reads of one run.
const MAX_REACH_READS: usize = 500;

/// Campaign-level insights fields.
pub const CAMPAIGN_FIELDS: &str =
    "campaign_id,campaign_name,spend,impressions,clicks,account_currency";
/// Ad-set-level insights fields.
pub const ADSET_FIELDS: &str =
    "campaign_id,adset_id,adset_name,spend,impressions,clicks,account_currency";

/// The resting cursor between runs of the stream, and where a read that did not finish stopped.
/// Nothing in it is a secret: paging is kept as Graph's `after` cursor, never as the `next` link
/// (which carries the access token).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Cursor {
    v: u32,
    /// The UTC day discovery last ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    discovery_day: Option<String>,
    /// The run being read, when a poll stopped before its last page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    run: Option<RunState>,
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
    /// The version of the run's day items: the start of its first poll.
    started_ms: i64,
    #[serde(default)]
    account_read: bool,
    #[serde(default)]
    currency: Option<String>,
    #[serde(default)]
    timezone: Option<String>,
    /// The insights level being read (an index into [`levels`]) and its next page.
    #[serde(default)]
    level: usize,
    #[serde(default)]
    after: Option<String>,
    #[serde(default)]
    level_pages: usize,
    /// Every page of every level was followed to its end.
    #[serde(default = "yes")]
    complete: bool,
    /// The ads' `url_tags` are needed (the first insights page had rows) and their read state.
    #[serde(default)]
    utm_needed: bool,
    #[serde(default)]
    utm_done: bool,
    #[serde(default)]
    utm_after: Option<String>,
    #[serde(default)]
    utm_pages: usize,
    /// `c:<campaign id>` or `a:<ad set id>` to the `utm_campaign` values found.
    #[serde(default)]
    utm: BTreeMap<String, Vec<String>>,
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
            account: bare_account_id(&req.platform_account_id).to_owned(),
            started_ms,
            account_read: false,
            currency: None,
            timezone: None,
            level: 0,
            after: None,
            level_pages: 0,
            complete: true,
            utm_needed: false,
            utm_done: false,
            utm_after: None,
            utm_pages: 0,
            utm: BTreeMap::new(),
            objects: BTreeSet::new(),
            reach_next: 0,
            reach: Vec::new(),
        }
    }
}

fn day_of(now: Timestamp) -> String {
    now.as_jiff()
        .to_zoned(jiff::tz::TimeZone::UTC)
        .date()
        .to_string()
}

fn normalise_status(code: i64) -> &'static str {
    match code {
        1 => "active",
        2 | 100 | 101 | 202 => "disabled",
        _ => "unknown",
    }
}

fn text<'v>(row: &'v Value, key: &str) -> Option<&'v str> {
    row.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

/// The insights levels a connection reads: `(is ad set, Graph level, fields)`.
fn levels(config: &MetaConfig) -> &'static [(bool, &'static str, &'static str)] {
    if config.adset_level {
        &[
            (false, "campaign", CAMPAIGN_FIELDS),
            (true, "adset", ADSET_FIELDS),
        ]
    } else {
        &[(false, "campaign", CAMPAIGN_FIELDS)]
    }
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

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct RowKey {
    adset: bool,
    object: String,
    date: Date,
}

/// The rows of one Graph page and where its next page starts (`after`), never the link itself.
fn page_of(reader: &Reader<'_>, body: &Value) -> Result<(Vec<Value>, Option<String>), ApiError> {
    let data = body
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| ApiError::Schema("the page has no data list".to_owned()))?
        .clone();
    let Some(link) = body.pointer("/paging/next").and_then(Value::as_str) else {
        return Ok((data, None));
    };
    let link = reader.same_origin(link)?;
    let after = link
        .query_pairs()
        .find(|(k, _)| k == "after")
        .map(|(_, v)| v.into_owned())
        .or_else(|| {
            body.pointer("/paging/cursors/after")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .filter(|a| !a.is_empty())
        .ok_or_else(|| ApiError::Schema("a paging link has no cursor".to_owned()))?;
    Ok((data, Some(after)))
}

impl MetaAdsConnector {
    fn system_cx(&self) -> Ctx {
        Ctx::system("integrations.meta_ads", self.clock.clone())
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
                    "Meta rejected the access token (error 190): reconnect Meta Ads",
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

    /// Account discovery: one item per account, each bound to its own ad account so the core
    /// stamps it with the projects that bind it (ADR-0112).
    async fn discovery(
        &self,
        reader: &mut Reader<'_>,
        cx: &ConnCtx,
        config: &MetaConfig,
        started_ms: i64,
    ) -> Result<Vec<NormalizedItem>, ApiError> {
        let rows = list_accounts(reader).await?;
        let expiry = reader.token_expiry().await?;
        let mut items = Vec::new();
        for row in &rows {
            let Some(id) = text(row, "account_id") else {
                return Err(ApiError::Schema("an ad account has no id".to_owned()));
            };
            if !config.allows(id) {
                continue;
            }
            let fact = AdAccountFactV1 {
                platform_account_id: bare_account_id(id).to_owned(),
                name: text(row, "name").unwrap_or_default().to_owned(),
                currency: text(row, "currency").unwrap_or_default().to_owned(),
                timezone: text(row, "timezone_name").unwrap_or_default().to_owned(),
                status: normalise_status(
                    row.get("account_status")
                        .and_then(Value::as_i64)
                        .unwrap_or(0),
                )
                .to_owned(),
            };
            items.push(NormalizedItem::ad_report_run(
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
                    token_expires_at: expiry,
                },
                started_ms,
            ));
        }
        Ok(items)
    }

    /// The completion item of a run.
    #[allow(clippy::too_many_arguments)]
    fn completion(
        cx: &ConnCtx,
        req: &AdRunRequest,
        st: &RunState,
        config: &MetaConfig,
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
                levels: levels(config)
                    .iter()
                    .map(|(adset, ..)| {
                        if *adset {
                            AdObjectKind::Adset
                        } else {
                            AdObjectKind::Campaign
                        }
                    })
                    .collect(),
                currency: st.currency.clone().filter(|_| ok),
                timezone: st.timezone.clone().filter(|_| ok),
                reach: if ok { st.reach.clone() } else { Vec::new() },
                accounts: Vec::new(),
                token_expires_at: None,
            },
            st.started_ms,
        )
    }

    /// Reads the ads' `url_tags` (a read-only nicety: never a reason to call a run incomplete).
    async fn read_utm(
        reader: &mut Reader<'_>,
        st: &mut RunState,
        act: &str,
        budget: &mut Spend,
    ) -> Result<Step, ApiError> {
        let base = reader.base().clone();
        while !st.utm_done {
            if !budget.take() {
                return Ok(Step::Yield);
            }
            let mut query = vec![
                (
                    "fields",
                    "campaign_id,adset_id,creative{url_tags}".to_owned(),
                ),
                ("limit", PAGE_LIMIT.to_owned()),
            ];
            if let Some(after) = &st.utm_after {
                query.push(("after", after.clone()));
            }
            let body = reader.get(graph_url(&base, &[act, "ads"], &query)).await?;
            let (ads, next) = page_of(reader, &body)?;
            for ad in &ads {
                let Some(value) = ad
                    .pointer("/creative/url_tags")
                    .and_then(Value::as_str)
                    .and_then(utm_campaign)
                else {
                    continue;
                };
                for (prefix, field) in [("c", "campaign_id"), ("a", "adset_id")] {
                    if let Some(id) = text(ad, field) {
                        let list = st.utm.entry(format!("{prefix}:{id}")).or_default();
                        if !list.contains(&value) {
                            list.push(value.clone());
                        }
                    }
                }
            }
            st.utm_pages += 1;
            match next {
                Some(after) if st.utm_pages < MAX_AD_PAGES => st.utm_after = Some(after),
                _ => st.utm_done = true,
            }
        }
        Ok(Step::Done)
    }

    /// Reads as much of one run as the budget allows, emitting the day items of every page it
    /// reads and, after the last page, the completion item. An error leaves `st` and `out`
    /// consistent with each other (they change together after each page).
    #[allow(clippy::too_many_arguments)]
    async fn advance(
        &self,
        reader: &mut Reader<'_>,
        cx: &ConnCtx,
        req: &AdRunRequest,
        config: &MetaConfig,
        st: &mut RunState,
        budget: &mut Spend,
        out: &mut Vec<NormalizedItem>,
    ) -> Result<Step, ApiError> {
        let act = format!("act_{}", st.account);
        let base = reader.base().clone();

        // 1. The account itself: currency, timezone, and the proof that access works.
        if !st.account_read {
            if !budget.take() {
                return Ok(Step::Yield);
            }
            let row = reader
                .get(graph_url(
                    &base,
                    &[&act],
                    &[("fields", crate::connector::ACCOUNT_FIELDS.to_owned())],
                ))
                .await?;
            st.currency = text(&row, "currency").map(str::to_owned);
            st.timezone = text(&row, "timezone_name").map(str::to_owned);
            st.account_read = true;
        }

        // 2. Insights, page by page; a page's days are emitted as soon as it is read.
        let range = time_range(req.window_from, req.window_to);
        let plan = levels(config);
        while st.level < plan.len() {
            let (adset, level, fields) = plan[st.level];
            if st.utm_needed
                && !st.utm_done
                && matches!(Self::read_utm(reader, st, &act, budget).await?, Step::Yield)
            {
                return Ok(Step::Yield);
            }
            if !budget.take() {
                return Ok(Step::Yield);
            }
            let mut query = vec![
                ("level", level.to_owned()),
                ("time_increment", "1".to_owned()),
                ("time_range", range.clone()),
                ("fields", fields.to_owned()),
                ("limit", PAGE_LIMIT.to_owned()),
            ];
            if let Some(after) = &st.after {
                query.push(("after", after.clone()));
            }
            let body = reader
                .get(graph_url(&base, &[&act, "insights"], &query))
                .await?;
            let (data, next) = page_of(reader, &body)?;
            if !data.is_empty() && !st.utm_done {
                // The first rows decide that the tags are needed (an empty answer never reads
                // them). The page is read again after them when the budget ends here.
                st.utm_needed = true;
                if matches!(Self::read_utm(reader, st, &act, budget).await?, Step::Yield) {
                    return Ok(Step::Yield);
                }
            }
            let mut rows = Vec::with_capacity(data.len());
            for row in &data {
                rows.push(parse_row(row, adset, st.currency.as_deref())?);
            }
            for (key, row) in rows {
                st.objects.insert(key.object.clone());
                let prefix = if key.adset { "a" } else { "c" };
                let utm_values = st
                    .utm
                    .get(&format!("{prefix}:{}", key.object))
                    .cloned()
                    .unwrap_or_default();
                out.push(NormalizedItem::ad_report_day(
                    AdReportDayV1 {
                        platform: PLATFORM.to_owned(),
                        ad_account_id: st.account.clone(),
                        object_kind: if key.adset {
                            AdObjectKind::Adset
                        } else {
                            AdObjectKind::Campaign
                        },
                        object_id: key.object,
                        object_name: row.name,
                        parent_object_id: row.parent,
                        date: key.date,
                        amount_minor: row.amount_minor,
                        currency: row.currency,
                        impressions: row.impressions,
                        clicks: row.clicks,
                        utm_values,
                        run_id: req.run_id,
                    },
                    st.started_ms,
                ));
            }
            st.level_pages += 1;
            match next {
                Some(after) if st.level_pages < MAX_INSIGHT_PAGES => st.after = Some(after),
                other => {
                    st.complete &= other.is_none();
                    st.level += 1;
                    st.after = None;
                    st.level_pages = 0;
                }
            }
        }

        // 3. Reach, separately and never summed.
        while st.reach_next < req.want_reach.len().min(MAX_REACH_READS) {
            let want = &req.want_reach[st.reach_next];
            if !budget.take() {
                return Ok(Step::Yield);
            }
            let target = graph_url(
                &base,
                &[&want.object_id, "insights"],
                &[
                    ("fields", "reach".to_owned()),
                    ("time_range", time_range(want.from, want.to)),
                ],
            );
            let body = reader.get(target).await?;
            let Some(data) = body.get("data").and_then(Value::as_array) else {
                return Err(ApiError::Schema(
                    "the reach answer has no data list".to_owned(),
                ));
            };
            if let Some(n) = data
                .first()
                .and_then(|r| r.get("reach"))
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<i64>().ok())
            {
                st.reach.push(AdReachWindowV1 {
                    object_id: want.object_id.clone(),
                    from: want.from,
                    to: want.to,
                    reach: n,
                    approximate: false,
                });
            }
            st.reach_next += 1;
        }

        // 4. The completion: authoritative only when every page was read.
        let outcome = if st.complete {
            AdRunOutcome::Ok
        } else {
            AdRunOutcome::Partial
        };
        out.push(Self::completion(
            cx,
            req,
            st,
            config,
            outcome,
            st.complete,
            true,
        ));
        Ok(Step::Done)
    }
}

#[derive(Debug, Clone)]
struct DayRow {
    name: String,
    parent: Option<String>,
    amount_minor: i64,
    currency: String,
    impressions: i64,
    clicks: i64,
}

fn time_range(from: Date, to: Date) -> String {
    format!(r#"{{"since":"{from}","until":"{to}"}}"#)
}

/// The `utm_campaign` value of a `url_tags` string (`a=b&utm_campaign=c`), read-only.
fn utm_campaign(tags: &str) -> Option<String> {
    form_urlencoded::parse(tags.trim_start_matches('?').as_bytes())
        .find(|(k, v)| k == "utm_campaign" && !v.is_empty())
        .map(|(_, v)| v.into_owned())
}

fn count(row: &Value, key: &str) -> Result<i64, ApiError> {
    match row.get(key) {
        None => Ok(0),
        Some(Value::String(s)) => s
            .parse::<i64>()
            .map_err(|_| ApiError::Schema(format!("`{key}` is not a whole number"))),
        Some(Value::Number(n)) => n
            .as_i64()
            .ok_or_else(|| ApiError::Schema(format!("`{key}` is not a whole number"))),
        Some(_) => Err(ApiError::Schema(format!("`{key}` has an unexpected type"))),
    }
}

fn parse_row(
    row: &Value,
    adset: bool,
    account_currency: Option<&str>,
) -> Result<(RowKey, DayRow), ApiError> {
    let schema = |m: &str| ApiError::Schema(m.to_owned());
    let (object_field, name_field) = if adset {
        ("adset_id", "adset_name")
    } else {
        ("campaign_id", "campaign_name")
    };
    let object =
        text(row, object_field).ok_or_else(|| schema("an insights row has no object id"))?;
    let date: Date = text(row, "date_start")
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| schema("an insights row has no valid date"))?;
    let currency = text(row, "account_currency")
        .or(account_currency)
        .ok_or_else(|| schema("an insights row has no currency"))?
        .to_owned();
    let amount_minor = row
        .get("spend")
        .and_then(Value::as_str)
        .and_then(|s| parse_minor(s, &currency))
        .ok_or_else(|| schema("an insights row has no readable spend"))?;
    Ok((
        RowKey {
            adset,
            object: object.to_owned(),
            date,
        },
        DayRow {
            name: text(row, name_field).unwrap_or_default().to_owned(),
            parent: adset
                .then(|| text(row, "campaign_id").map(str::to_owned))
                .flatten(),
            amount_minor,
            currency,
            impressions: count(row, "impressions")?,
            clicks: count(row, "clicks")?,
        },
    ))
}

#[async_trait]
impl SyncSource for MetaAdsConnector {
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
                message: format!("Meta Ads has no stream `{stream}`"),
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
        let config = MetaConfig::parse(&cx.connection.config).map_err(bad_config)?;
        let key = Self::gate_key(cx);
        let mut reader = self.client.reader(Via::of(&self.base, cx, &key));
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
            match self.discovery(&mut reader, cx, &config, started_ms).await {
                Ok(found) => {
                    items.extend(found);
                    state.discovery_day = Some(today);
                    // The listing and the token check are a few calls of the budget.
                    spend.left = spend.left.saturating_sub(2);
                }
                Err(ApiError::TokenInvalid) => {
                    let wanted = self.plan(&sys, cx).await.unwrap_or_default();
                    self.fail_token(&wanted).await;
                    return Err(ApiError::TokenInvalid.into());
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
                .advance(
                    &mut reader,
                    cx,
                    req,
                    &config,
                    &mut run,
                    &mut spend,
                    &mut items,
                )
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
                        &config,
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
                    tracing::warn!(run = %req.run_id, "Meta answered in an unexpected shape");
                    items.truncate(mark);
                    self.fail_schema(req.run_id, &detail).await;
                    state.done.push(req.run_id);
                }
                Err(other) => {
                    let error = match other {
                        ApiError::Throttled(retry_after) => {
                            ConnectorError::RateLimited { retry_after }
                        }
                        e => ConnectorError::from(e),
                    };
                    if items.is_empty() {
                        return Err(error);
                    }
                    // Pages already read are kept: they are emitted now and the run resumes
                    // after them (the error comes again, with its delay, if it persists).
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

impl MetaAdsConnector {
    async fn plan(&self, sys: &Ctx, cx: &ConnCtx) -> Result<Vec<AdRunRequest>, ConnectorError> {
        self.ads
            .get()
            .plan(sys, crate::connector::PROVIDER_ID, cx.connection.id)
            .await
            .map_err(|e| ConnectorError::Transient(format!("the import plan failed: {e}")))
    }
}
