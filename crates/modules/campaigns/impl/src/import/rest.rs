//! The service side of the import's REST routes (plan D12): the account list and switch, the
//! resync request, the mapping queue and its edits, the run history and the unattributed view.
//! Agents are refused on every one of them; the reads are project-filtered like the other
//! collections and an id outside the caller's projects is `NotFound`. Nothing here reads or
//! returns the connection an account was discovered through.

use std::collections::HashMap;

use sqlx::QueryBuilder;
use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_campaigns_api::{
    AdAccount, AdAccountList, AdAccountPatch, AdAccountSwitch, AdImportRun, AdImportRunList,
    AdObject, AdObjectList, AdObjectPatch, AdObjectSuggestion, AdResync, AdUnattributed,
    AdUnattributedList, CampaignsError, MODULE, Money,
};
use wrapt_core::principal::ProjectSet;
use wrapt_core::{Ctx, Date, FieldError, Timestamp};
use wrapt_db::Tx;

use super::repo::{self, ACCOUNT_COLUMNS, AccountRow};
use super::status::{self, Notice, change_status};
use super::tick;
use crate::repo::{Which, project_of, read_campaign};
use crate::service::spend::refuse_agent;
use crate::service::{Failure, Service, in_tx, is_admin};

/// Objects listed at most.
const OBJECT_LIMIT: i64 = 500;
/// Runs listed at most.
const RUN_LIMIT: i64 = 100;
/// The default resync window, in days ending yesterday.
const RESYNC_DAYS: i64 = 90;

/// Whether the caller reaches `project` (the id routes derive the project from the row).
fn reaches(cx: &Ctx, project: Option<Uuid>) -> bool {
    let p = cx.principal();
    let project = project_of(project);
    match &p.projects {
        ProjectSet::Unscoped | ProjectSet::All => true,
        ProjectSet::List(ids) => {
            ids.contains(&project)
                && !p
                    .modules_off
                    .iter()
                    .any(|o| o.project == project && o.module == MODULE)
        }
    }
}

fn account_view(a: &AccountRow) -> AdAccount {
    AdAccount {
        id: a.id,
        platform: a.platform.clone(),
        platform_account_id: a.platform_account_id.clone(),
        name: a.name.clone(),
        currency: a.currency.clone(),
        timezone: a.timezone.clone(),
        status: a.status.clone(),
        status_detail: a.status_detail.clone(),
        project_id: project_of(a.project_id),
        backfill_from: a.backfill_from,
        last_success_at: a.last_success_at,
        token_expires_at: a.token_expires_at,
    }
}

#[derive(sqlx::FromRow)]
struct ObjectView {
    id: Uuid,
    ad_account_id: Uuid,
    platform: String,
    platform_object_id: String,
    kind: String,
    name: String,
    parent_id: Option<Uuid>,
    mapping_state: String,
    campaign_id: Option<Uuid>,
    how: Option<String>,
    ignore_reason: Option<String>,
    first_seen_at: Timestamp,
    last_seen_at: Timestamp,
    currency: String,
    project_id: Option<Uuid>,
    utm_values: Vec<String>,
    parent_name: Option<String>,
    spend: Option<i64>,
}

/// The object list up to the 30-day window's first bound (`d.date >= `).
const OBJECT_SELECT_HEAD: &str = "SELECT o.id, o.ad_account_id, a.platform, o.platform_object_id, o.kind, \
    o.name, o.parent_id, o.mapping_state, m.campaign_id, m.how, o.ignore_reason, o.first_seen_at, \
    o.last_seen_at, a.currency, a.project_id, o.utm_values, \
    (SELECT p.name FROM campaigns.platform_object p WHERE p.id = o.parent_id) AS parent_name, \
    (SELECT sum(d.amount_minor)::bigint FROM campaigns.ad_spend_day d \
     WHERE d.platform_object_id = o.id AND d.superseded_at IS NULL AND d.currency = a.currency \
     AND d.date >= ";
/// The rest of it.
const OBJECT_SELECT_TAIL: &str = ") AS spend FROM campaigns.platform_object o \
    JOIN campaigns.ad_account a ON a.id = o.ad_account_id \
    LEFT JOIN campaigns.ad_mapping m ON m.platform_object_id = o.id";

#[derive(sqlx::FromRow)]
struct RunView {
    id: Uuid,
    ad_account_id: Uuid,
    kind: String,
    status: String,
    window_from: Date,
    window_to: Date,
    days_read: i64,
    days_changed: i64,
    entries_written: i64,
    error_code: Option<String>,
    requested_at: Timestamp,
    started_at: Option<Timestamp>,
    finished_at: Option<Timestamp>,
}

const RUN_COLUMNS: &str = "r.id, r.ad_account_id, r.kind, r.status, r.window_from, r.window_to, r.days_read, \
    r.days_changed, r.entries_written, r.error_code, r.requested_at, r.started_at, r.finished_at";

fn run_view(r: RunView) -> AdImportRun {
    AdImportRun {
        id: r.id,
        account_id: r.ad_account_id,
        kind: r.kind,
        status: r.status,
        window_from: r.window_from,
        window_to: r.window_to,
        days_read: r.days_read,
        days_changed: r.days_changed,
        entries_written: r.entries_written,
        error_code: r.error_code,
        requested_at: r.requested_at,
        started_at: r.started_at,
        finished_at: r.finished_at,
    }
}

fn field(pointer: &str, code: &str, message: &str) -> CampaignsError {
    CampaignsError::Invalid(vec![FieldError::new(pointer, code, message)])
}

impl Service {
    /// The common gate: the module is on, the caller is not an agent and may use Campaigns.
    pub(crate) fn import_access(&self, cx: &Ctx, action: Action) -> Result<(), CampaignsError> {
        self.enabled(cx)?;
        refuse_agent(cx)?;
        self.module_access(cx, action)
    }

    pub(crate) async fn import_accounts_in(&self, cx: &Ctx) -> Result<AdAccountList, Failure> {
        self.import_access(cx, Action::Read)?;
        let scope = self.collection(cx).await?;
        let mut q = QueryBuilder::new(format!(
            "SELECT {ACCOUNT_COLUMNS} FROM campaigns.ad_account WHERE true"
        ));
        scope.push(&mut q, "project_id");
        q.push(" ORDER BY created_at, id");
        let mut tx = self.begin_read(cx).await?;
        let rows: Vec<AccountRow> = q.build_query_as().fetch_all(&mut *tx).await?;
        tx.rollback().await.map_err(Failure::from)?;
        Ok(AdAccountList {
            items: rows.iter().map(account_view).collect(),
        })
    }

    /// Switches an account on or off: administrators only.
    pub(crate) async fn import_patch_account_in(
        &self,
        cx: &Ctx,
        id: Uuid,
        patch: AdAccountPatch,
    ) -> Result<AdAccount, Failure> {
        self.import_access(cx, Action::Write)?;
        if !is_admin(cx) {
            return Err(CampaignsError::NotAdmin.into());
        }
        match (patch.status, patch.backfill_from) {
            (None, _) => {
                return Err(field(
                    "/status",
                    "required",
                    "Say whether to switch the account on or off.",
                )
                .into());
            }
            (Some(AdAccountSwitch::Off), Some(_)) => {
                return Err(field(
                    "/backfill_from",
                    "not_with_off",
                    "A start date goes with switching the account on.",
                )
                .into());
            }
            _ => {}
        }
        let (s, caller) = (self.clone(), cx.clone());
        let (account, notices) = in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, patch) = (s.clone(), caller.clone(), patch.clone());
            Box::pin(async move {
                let account = repo::account_by_id(tx, id, true)
                    .await?
                    .filter(|a| reaches(&cx, a.project_id))
                    .ok_or(CampaignsError::NotFound)?;
                let mut notices: Vec<Notice> = Vec::new();
                match patch.status {
                    Some(AdAccountSwitch::On) => {
                        if let Some(from) = patch.backfill_from {
                            let (today, _) = tick::local(cx.now(), &account.timezone);
                            if from > today {
                                return Err(field(
                                    "/backfill_from",
                                    "in_the_future",
                                    "The start date cannot be in the future.",
                                )
                                .into());
                            }
                        }
                        s.switch_account_on(tx, &cx, id, patch.backfill_from, &mut notices)
                            .await?;
                    }
                    _ => {
                        change_status(
                            &s.deps.events,
                            tx,
                            &account,
                            "off",
                            "",
                            cx.now(),
                            &mut notices,
                        )
                        .await?;
                        // Nothing in flight may land after the switch (M5).
                        repo::cancel_open_runs(tx, id, "switched_off", cx.now()).await?;
                    }
                }
                let fresh = repo::account_by_id(tx, id, false)
                    .await?
                    .ok_or(CampaignsError::NotFound)?;
                Ok((fresh, notices))
            })
        })
        .await?;
        status::deliver(&self.deps, cx, &notices).await;
        Ok(account_view(&account))
    }

    /// Requests a re-read of a window of an active account: an administrator, or the owner of a
    /// campaign one of the account's objects is mapped to.
    pub(crate) async fn import_resync_in(
        &self,
        cx: &Ctx,
        id: Uuid,
        body: AdResync,
    ) -> Result<AdImportRun, Failure> {
        self.import_access(cx, Action::Write)?;
        let caller = cx.clone();
        in_tx(&self.deps.db, cx, move |tx| {
            let (cx, body) = (caller.clone(), body.clone());
            Box::pin(async move {
                let account = repo::account_by_id(tx, id, true)
                    .await?
                    .filter(|a| reaches(&cx, a.project_id))
                    .ok_or(CampaignsError::NotFound)?;
                let me = cx.principal().user_id.as_uuid();
                if !is_admin(&cx) {
                    let owns: bool = sqlx::query_scalar(
                        "SELECT EXISTS (SELECT 1 FROM campaigns.ad_mapping m \
                         JOIN campaigns.platform_object o ON o.id = m.platform_object_id \
                         JOIN campaigns.campaign c ON c.id = m.campaign_id \
                         WHERE o.ad_account_id = $1 AND c.owner_id = $2 AND c.deleted_at IS NULL)",
                    )
                    .bind(id)
                    .bind(me)
                    .fetch_one(&mut **tx)
                    .await?;
                    if !owns {
                        return Err(CampaignsError::Forbidden.into());
                    }
                }
                if account.status != "active" {
                    return Err(CampaignsError::ImportAccountInactive.into());
                }
                let now = cx.now();
                let (today, _) = tick::local(now, &account.timezone);
                let yesterday = tick::add_days(today, -1);
                let to = body.to.unwrap_or(yesterday);
                if to > yesterday {
                    return Err(field(
                        "/to",
                        "too_late",
                        "Today is never imported; the last day is yesterday.",
                    )
                    .into());
                }
                let floor = tick::twelve_months_back(today);
                let from = body
                    .from
                    .unwrap_or_else(|| tick::add_days(to, 1 - RESYNC_DAYS).max(floor));
                if from < floor {
                    return Err(field(
                        "/from",
                        "too_early",
                        "The importer reads at most twelve months back.",
                    )
                    .into());
                }
                if from > to {
                    return Err(
                        field("/from", "after_to", "The first day is after the last day.").into(),
                    );
                }
                let run = repo::insert_run(tx, id, "resync", from, to, None, Some(me), now)
                    .await?
                    .ok_or(CampaignsError::ImportRunOpen)?;
                let view: RunView = sqlx::query_as(sqlx::AssertSqlSafe(format!(
                    "SELECT {RUN_COLUMNS} FROM campaigns.import_run r WHERE r.id = $1"
                )))
                .bind(run)
                .fetch_one(&mut **tx)
                .await?;
                Ok(run_view(view))
            })
        })
        .await
    }

    pub(crate) async fn import_objects_in(
        &self,
        cx: &Ctx,
        state: Option<String>,
    ) -> Result<AdObjectList, Failure> {
        self.import_access(cx, Action::Read)?;
        let states: Option<Vec<String>> = match state.as_deref() {
            None | Some("queue") => Some(vec!["unmapped".into(), "ambiguous".into()]),
            Some("all") => None,
            Some(s @ ("unmapped" | "ambiguous" | "mapped" | "ignored")) => Some(vec![s.into()]),
            Some(_) => {
                return Err(field(
                    "/state",
                    "unknown",
                    "State is queue, all, unmapped, ambiguous, mapped or ignored.",
                )
                .into());
            }
        };
        let scope = self.collection(cx).await?;
        let (today, _) = tick::local(cx.now(), "UTC");
        let mut q = QueryBuilder::new(OBJECT_SELECT_HEAD);
        q.push_bind(tick::add_days(today, -30))
            .push(" AND d.date <= ")
            .push_bind(today)
            .push(OBJECT_SELECT_TAIL)
            .push(" WHERE true");
        if let Some(states) = states {
            q.push(" AND o.mapping_state = ANY(")
                .push_bind(states)
                .push(")");
        }
        scope.push(&mut q, "a.project_id");
        q.push(" ORDER BY spend DESC NULLS LAST, o.first_seen_at, o.id LIMIT ")
            .push_bind(OBJECT_LIMIT + 1);
        let mut tx = self.begin_read(cx).await?;
        let mut rows: Vec<ObjectView> = q.build_query_as().fetch_all(&mut *tx).await?;
        let truncated = i64::try_from(rows.len()).unwrap_or(i64::MAX) > OBJECT_LIMIT;
        rows.truncate(usize::try_from(OBJECT_LIMIT).unwrap_or(usize::MAX));
        let items = self.object_views(&mut tx, cx, rows).await?;
        tx.rollback().await.map_err(Failure::from)?;
        Ok(AdObjectList { items, truncated })
    }

    /// The views of `rows`, naming a mapped campaign only when the caller can read it.
    async fn object_views(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        rows: Vec<ObjectView>,
    ) -> Result<Vec<AdObject>, Failure> {
        let mut keys: HashMap<Uuid, Option<String>> = HashMap::new();
        for r in &rows {
            if let Some(c) = r.campaign_id
                && let std::collections::hash_map::Entry::Vacant(slot) = keys.entry(c)
            {
                let key = match read_campaign(tx, cx.principal(), Which::Id(c), false).await {
                    Ok(row) => Some(row.key()),
                    Err(Failure::Error(CampaignsError::NotFound)) => None,
                    Err(e) => return Err(e),
                };
                slot.insert(key);
            }
        }
        let mut suggestions = self.suggestions(tx, cx, &rows).await?;
        Ok(rows
            .into_iter()
            .map(|r| {
                let mut utm_values: Vec<String> = Vec::new();
                for v in &r.utm_values {
                    let v = v.trim();
                    if !v.is_empty() && !utm_values.iter().any(|u| u == v) {
                        utm_values.push(v.to_owned());
                    }
                }
                AdObject {
                    suggestion: suggestions.remove(&r.id),
                    utm_values,
                    parent_name: r.parent_name,
                    id: r.id,
                    account_id: r.ad_account_id,
                    platform: r.platform,
                    platform_object_id: r.platform_object_id,
                    kind: r.kind,
                    name: r.name,
                    parent_id: r.parent_id,
                    state: r.mapping_state,
                    campaign: r.campaign_id.and_then(|c| keys.get(&c).cloned().flatten()),
                    how: r.how,
                    ignore_reason: r.ignore_reason,
                    spend_30d: r.spend.map(|amount_minor| Money {
                        amount_minor,
                        currency: r.currency.clone(),
                    }),
                    first_seen_at: r.first_seen_at,
                    last_seen_at: r.last_seen_at,
                }
            })
            .collect())
    }

    /// The suggested campaign of each queued object, by object id. A suggestion exists only for a
    /// UTM value that is an open campaign key of the object's project in a letter case the
    /// mapper does not read (it maps slugs only); similarity is never used (ADR-0107). A
    /// campaign the caller cannot read is never suggested and never named.
    async fn suggestions(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        rows: &[ObjectView],
    ) -> Result<HashMap<Uuid, AdObjectSuggestion>, Failure> {
        let mut out = HashMap::new();
        let mut by_project: HashMap<Uuid, Vec<(Uuid, String)>> = HashMap::new();
        let mut readable: HashMap<Uuid, bool> = HashMap::new();
        for r in rows {
            if !matches!(r.mapping_state.as_str(), "unmapped" | "ambiguous")
                || r.utm_values.iter().all(|v| v.trim().is_empty())
            {
                continue;
            }
            let project = project_of(r.project_id);
            if let std::collections::hash_map::Entry::Vacant(slot) = by_project.entry(project) {
                let mut q = QueryBuilder::new(
                    "SELECT c.id, c.number, c.status FROM campaigns.campaign c \
                     WHERE c.deleted_at IS NULL AND ",
                );
                crate::repo::push_in_project(&mut q, "c.project_id", project);
                q.push(" ORDER BY c.number");
                let found: Vec<(Uuid, i64, String)> =
                    q.build_query_as().fetch_all(&mut **tx).await?;
                slot.insert(
                    found
                        .into_iter()
                        .filter(|(_, _, status)| {
                            wrapt_campaigns_api::CampaignStatus::parse(status)
                                .is_some_and(|s| !crate::lifecycle::closed_refuses(s, None))
                        })
                        .map(|(id, number, _)| {
                            (id, format!("{}-{number}", wrapt_campaigns_api::PREFIX))
                        })
                        .collect(),
                );
            }
            let candidates = by_project
                .get(&project)
                .map(Vec::as_slice)
                .unwrap_or_default();
            for value in r
                .utm_values
                .iter()
                .map(|v| v.trim())
                .filter(|v| !v.is_empty())
            {
                let Some((id, key)) = candidates
                    .iter()
                    .find(|(_, key)| key.eq_ignore_ascii_case(value))
                else {
                    continue;
                };
                let ok = match readable.get(id) {
                    Some(ok) => *ok,
                    None => {
                        let ok =
                            match read_campaign(tx, cx.principal(), Which::Id(*id), false).await {
                                Ok(_) => true,
                                Err(Failure::Error(CampaignsError::NotFound)) => false,
                                Err(e) => return Err(e),
                            };
                        readable.insert(*id, ok);
                        ok
                    }
                };
                if !ok {
                    continue;
                }
                let reason = if value == key {
                    format!("utm_campaign \"{value}\" is the key {key}, not its slug")
                } else {
                    format!("utm_campaign \"{value}\" is the key {key} in another case")
                };
                out.insert(
                    r.id,
                    AdObjectSuggestion {
                        campaign: key.clone(),
                        reason,
                    },
                );
                break;
            }
        }
        Ok(out)
    }

    /// Maps, unmaps, ignores or un-ignores one object.
    pub(crate) async fn import_patch_object_in(
        &self,
        cx: &Ctx,
        id: Uuid,
        patch: AdObjectPatch,
    ) -> Result<AdObject, Failure> {
        self.import_access(cx, Action::Write)?;
        let acts = u8::from(patch.campaign.is_some()) + u8::from(patch.ignored.is_some());
        if acts != 1 {
            return Err(field(
                "/campaign",
                "one_change",
                "Send either campaign (a key, or null to clear) or ignored.",
            )
            .into());
        }
        let reason = patch.ignore_reason.as_deref().map(str::trim);
        match (patch.ignored, reason) {
            (Some(true), None | Some("")) => {
                return Err(field(
                    "/ignore_reason",
                    "required",
                    "Say why the object is ignored.",
                )
                .into());
            }
            (Some(true), Some(r)) if r.chars().count() > 500 => {
                return Err(field("/ignore_reason", "too_long", "At most 500 characters.").into());
            }
            (Some(false) | None, Some(_)) => {
                return Err(field(
                    "/ignore_reason",
                    "not_here",
                    "A reason goes with ignoring an object.",
                )
                .into());
            }
            _ => {}
        }
        if let Some(Some(key)) = &patch.campaign
            && crate::repo::parse_key(key).is_none()
        {
            return Err(field("/campaign", "invalid", "A campaign key, such as MC-7.").into());
        }
        let (s, caller) = (self.clone(), cx.clone());
        let reason = reason.map(str::to_owned);
        in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, patch, reason) = (s.clone(), caller.clone(), patch.clone(), reason.clone());
            Box::pin(async move {
                let o = repo::object_by_id(tx, id)
                    .await?
                    .ok_or(CampaignsError::NotFound)?;
                repo::account_by_id(tx, o.ad_account_id, true)
                    .await?
                    .filter(|a| reaches(&cx, a.project_id))
                    .ok_or(CampaignsError::NotFound)?;
                match (&patch.campaign, patch.ignored) {
                    (Some(target), _) => {
                        s.map_object_tx(tx, &cx, id, target.as_deref()).await?;
                    }
                    (None, Some(true)) => {
                        if o.mapping_state == "mapped" {
                            s.map_object_tx(tx, &cx, id, None).await?;
                        }
                        sqlx::query(
                            "UPDATE campaigns.platform_object SET mapping_state = 'ignored', ignore_reason = $2 WHERE id = $1",
                        )
                        .bind(id)
                        .bind(reason.as_deref())
                        .execute(&mut **tx)
                        .await?;
                    }
                    (None, _) => {
                        sqlx::query(
                            "UPDATE campaigns.platform_object SET mapping_state = 'unmapped', ignore_reason = NULL \
                             WHERE id = $1 AND mapping_state = 'ignored'",
                        )
                        .bind(id)
                        .execute(&mut **tx)
                        .await?;
                    }
                }
                let mut q = QueryBuilder::new(OBJECT_SELECT_HEAD);
                let (today, _) = tick::local(cx.now(), "UTC");
                q.push_bind(tick::add_days(today, -30))
                    .push(" AND d.date <= ")
                    .push_bind(today)
                    .push(OBJECT_SELECT_TAIL)
                    .push(" WHERE o.id = ")
                    .push_bind(id);
                let row: ObjectView = q.build_query_as().fetch_one(&mut **tx).await?;
                let mut views = s.object_views(tx, &cx, vec![row]).await?;
                views.pop().ok_or_else(|| CampaignsError::NotFound.into())
            })
        })
        .await
    }

    pub(crate) async fn import_runs_in(
        &self,
        cx: &Ctx,
        account: Option<Uuid>,
    ) -> Result<AdImportRunList, Failure> {
        self.import_access(cx, Action::Read)?;
        let scope = self.collection(cx).await?;
        let mut q = QueryBuilder::new(format!(
            "SELECT {RUN_COLUMNS} FROM campaigns.import_run r \
             JOIN campaigns.ad_account a ON a.id = r.ad_account_id WHERE true"
        ));
        if let Some(account) = account {
            q.push(" AND r.ad_account_id = ").push_bind(account);
        }
        scope.push(&mut q, "a.project_id");
        q.push(" ORDER BY r.requested_at DESC, r.id DESC LIMIT ")
            .push_bind(RUN_LIMIT + 1);
        let mut tx = self.begin_read(cx).await?;
        let mut rows: Vec<RunView> = q.build_query_as().fetch_all(&mut *tx).await?;
        tx.rollback().await.map_err(Failure::from)?;
        let truncated = i64::try_from(rows.len()).unwrap_or(i64::MAX) > RUN_LIMIT;
        rows.truncate(usize::try_from(RUN_LIMIT).unwrap_or(usize::MAX));
        Ok(AdImportRunList {
            items: rows.into_iter().map(run_view).collect(),
            truncated,
        })
    }

    /// Imported spend that no campaign owns, per platform, month and currency. An ad set whose ad
    /// campaign reports the day is already inside that campaign's total, and a campaign's total
    /// is net of its mapped ad sets, as the mapping engine counts them.
    pub(crate) async fn import_unattributed_in(
        &self,
        cx: &Ctx,
    ) -> Result<AdUnattributedList, Failure> {
        self.import_access(cx, Action::Read)?;
        let scope = self.collection(cx).await?;
        let mut q = QueryBuilder::new(
            "WITH cur AS (SELECT platform_object_id, date, amount_minor, currency \
               FROM campaigns.ad_spend_day WHERE superseded_at IS NULL), \
             unowned AS (SELECT a.platform, o.id AS object, d.date, d.currency, \
               CASE WHEN o.kind = 'campaign' THEN GREATEST(d.amount_minor - COALESCE(( \
                 SELECT sum(c2.amount_minor) FROM campaigns.platform_object k \
                 JOIN cur c2 ON c2.platform_object_id = k.id AND c2.date = d.date \
                 WHERE k.parent_id = o.id AND k.mapping_state = 'mapped'), 0), 0) \
                 ELSE d.amount_minor END AS amount \
               FROM cur d JOIN campaigns.platform_object o ON o.id = d.platform_object_id \
               JOIN campaigns.ad_account a ON a.id = o.ad_account_id \
               WHERE o.mapping_state IN ('unmapped', 'ambiguous') \
               AND (o.kind = 'campaign' OR o.parent_id IS NULL OR NOT EXISTS ( \
                 SELECT 1 FROM cur p WHERE p.platform_object_id = o.parent_id AND p.date = d.date))",
        );
        scope.push(&mut q, "a.project_id");
        q.push(
            ") SELECT platform, to_char(date, 'YYYY-MM') AS month, currency, sum(amount)::bigint AS amount, \
             count(DISTINCT object) AS objects FROM unowned GROUP BY platform, month, currency \
             HAVING sum(amount) > 0 ORDER BY month DESC, platform, currency",
        );
        let mut tx = self.begin_read(cx).await?;
        let rows: Vec<(String, String, String, i64, i64)> =
            q.build_query_as().fetch_all(&mut *tx).await?;
        tx.rollback().await.map_err(Failure::from)?;
        Ok(AdUnattributedList {
            items: rows
                .into_iter()
                .map(
                    |(platform, month, currency, amount_minor, objects)| AdUnattributed {
                        platform,
                        month,
                        amount: Money {
                            amount_minor,
                            currency,
                        },
                        objects,
                    },
                )
                .collect(),
        })
    }
}
