//! Promotion (plan D6): on a completion item that is `complete && access_confirmed` the run's
//! staged days become versioned days and imported `spend_entry` rows in ONE transaction (the
//! consumer's, which also holds the purge fence `FOR SHARE`). A failed, partial or unconfirmed run
//! changes nothing and its staged rows are deleted. Restatements are versions: identical numbers
//! write nothing, changed numbers write version n+1 and supersede n, and the entry's history gets
//! "revised from X to Y by import run N". A day the platform no longer reports is restated to 0
//! only because this completion is authoritative and covers the day. A closed campaign is frozen:
//! its days are stored with `campaign_frozen` and its entries are not touched. Hand entries are
//! never read or written; two objects of one campaign on one day keep two entries.

use std::collections::{BTreeSet, HashMap, HashSet};

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_campaigns_api::{FieldChange, SpendDeletedV1, SpendRecordedV1, SpendUpdatedV1};
use wrapt_core::principal::{Principal, SYSTEM_USER_ID};
use wrapt_core::{Ctx, Date, Timestamp};
use wrapt_db::Tx;
use wrapt_integrations_api::ads::{AdObjectKind, AdReportRunV1, AdRunOutcome};

use super::mapping::{self, Candidate, Effective, Kind, Raw, Resolution};
use super::repo::{self, AccountRow, Counts, DayRow, RunRow};
use super::status::{Notice, change_status};
use super::tick;
use crate::events::facets;
use crate::repo::{CampaignRow, Which, project_of, read_campaign};
use crate::service::{Failure, Service, next_version, require_open, unavailable};

/// Campaign rows read once per promotion, `None` for a campaign that is gone.
#[derive(Default)]
struct Campaigns(HashMap<Uuid, Option<CampaignRow>>);

impl Campaigns {
    async fn get(&mut self, tx: &mut Tx, id: Uuid) -> Result<Option<&CampaignRow>, Failure> {
        if let std::collections::hash_map::Entry::Vacant(slot) = self.0.entry(id) {
            // Locked on first read and held to the end of the transaction, so a close that commits
            // meanwhile cannot be missed (it waits for us or we see it).
            let row = match read_campaign(tx, &Principal::system(), Which::Id(id), true).await {
                Ok(row) => Some(row),
                Err(Failure::Error(wrapt_campaigns_api::CampaignsError::NotFound)) => None,
                Err(e) => return Err(e),
            };
            slot.insert(row);
        }
        Ok(self.0.get(&id).and_then(Option::as_ref))
    }

    /// Locks `ids` now, in id order, so promotions that touch the same campaigns lock them alike.
    async fn lock_in_order(&mut self, tx: &mut Tx, mut ids: Vec<Uuid>) -> Result<(), Failure> {
        ids.sort();
        ids.dedup();
        for id in ids {
            self.get(tx, id).await?;
        }
        Ok(())
    }

    async fn closed(&mut self, tx: &mut Tx, id: Uuid) -> Result<bool, Failure> {
        Ok(self
            .get(tx, id)
            .await?
            .is_some_and(|c| require_open(c).is_err()))
    }
}

pub(crate) fn channel_of(platform: &str) -> &'static str {
    match platform {
        "meta" => "Meta Ads",
        "google" => "Google Ads",
        "linkedin" => "LinkedIn Ads",
        _ => "Ad platform",
    }
}

fn push_history(
    history: &Value,
    now: Timestamp,
    from: &Value,
    to: &Value,
) -> Result<Value, Failure> {
    let mut lines = history.as_array().cloned().unwrap_or_default();
    lines.push(json!({
        "at": serde_json::to_value(now).map_err(unavailable)?,
        "by": SYSTEM_USER_ID.as_uuid(),
        "from": from,
        "to": to,
    }));
    Ok(Value::Array(lines))
}

/// How a run that could not be promoted ends: its staged rows are deleted and nothing else changes.
pub(crate) async fn fail_run(
    tx: &mut Tx,
    run: Uuid,
    code: &str,
    now: Timestamp,
) -> Result<(), Failure> {
    repo::delete_stage(tx, run).await?;
    repo::finish_run(tx, run, "failed", Some(code), Counts::default(), now).await
}

impl Service {
    /// The campaigns the rules may map to inside `project`.
    async fn candidates(&self, tx: &mut Tx, project: Uuid) -> Result<Vec<Candidate>, Failure> {
        let mut q = sqlx::QueryBuilder::new(
            "SELECT c.id, c.number, c.slug FROM campaigns.campaign c WHERE c.deleted_at IS NULL AND ",
        );
        crate::repo::push_in_project(&mut q, "c.project_id", project);
        let rows: Vec<(Uuid, i64, String)> = q.build_query_as().fetch_all(&mut **tx).await?;
        Ok(rows
            .into_iter()
            .map(|(id, number, slug)| Candidate {
                id,
                key: format!("{}-{number}", wrapt_campaigns_api::PREFIX),
                slug: slug.to_lowercase(),
            })
            .collect())
    }

    /// Runs the rules over every object the account has not mapped; returns the objects that were
    /// mapped now.
    async fn apply_rules(
        &self,
        tx: &mut Tx,
        account: &AccountRow,
        now: Timestamp,
        campaigns: &mut Campaigns,
    ) -> Result<Vec<Uuid>, Failure> {
        let free = repo::free_objects(tx, account.id).await?;
        if free.is_empty() {
            return Ok(Vec::new());
        }
        let naming = self.deps.settings.get(&crate::settings::IMPORT_NAMING_RULE);
        let candidates = self.candidates(tx, project_of(account.project_id)).await?;
        let mut mapped = Vec::new();
        for o in free {
            match mapping::resolve(&o.utm_values, &o.name, &candidates, naming) {
                Resolution::Mapped { campaign, how } => {
                    repo::set_mapping(tx, o.id, campaign, how.as_str(), None, now).await?;
                    mapped.push(o.id);
                    if let Some(row) = campaigns.get(tx, campaign).await?.cloned() {
                        let key = row.key();
                        self.emit_object_mapped(
                            tx,
                            account,
                            &o,
                            &row,
                            "mapped",
                            Some(how.as_str()),
                            None,
                            Some(&key),
                        )
                        .await?;
                    }
                }
                Resolution::Ambiguous if o.mapping_state != "ambiguous" => {
                    repo::clear_mapping(tx, o.id, "ambiguous").await?;
                }
                Resolution::Unmapped if o.mapping_state == "ambiguous" => {
                    repo::clear_mapping(tx, o.id, "unmapped").await?;
                }
                _ => {}
            }
        }
        Ok(mapped)
    }

    /// Promotes the staged days of an authoritative completion. `account` is locked and `run` is
    /// open. Returns after the run is marked completed (or failed).
    pub(crate) async fn promote_run(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        run: &RunRow,
        account: &AccountRow,
        done: &AdReportRunV1,
        notices: &mut Vec<Notice>,
    ) -> Result<(), Failure> {
        let now = cx.now();
        let project = project_of(account.project_id);
        if account.status != "active" {
            return fail_run(tx, run.id, "account_not_active", now).await;
        }
        // Money writes wait for a currency change and then see the new currency.
        crate::lead_repo::lock_money_shared(tx, Some(project)).await?;
        let company = self.company_currency(Some(project)).await?;
        if account.currency != company {
            change_status(
                &self.deps.events,
                tx,
                account,
                "blocked_currency",
                "The account currency differs from the project's",
                now,
                notices,
            )
            .await?;
            return fail_run(tx, run.id, "currency_mismatch", now).await;
        }

        let staged = repo::staged_for_run(tx, run.id).await?;
        let mut campaigns = Campaigns::default();
        // Every campaign the account is mapped to is locked before any status is read (M4).
        let held: Vec<Uuid> = repo::mappings_of(tx, account.id)
            .await?
            .values()
            .copied()
            .collect();
        campaigns.lock_in_order(tx, held).await?;
        let newly_mapped = self.apply_rules(tx, account, now, &mut campaigns).await?;
        let mapping = repo::mappings_of(tx, account.id).await?;

        // 1. The raw versions.
        let mut counts = Counts {
            days_read: i64::try_from(staged.len()).unwrap_or(i64::MAX),
            ..Counts::default()
        };
        let mut touched: BTreeSet<(Uuid, Date)> = BTreeSet::new();
        let mut seen: HashSet<(Uuid, Date)> = HashSet::new();
        for s in &staged {
            seen.insert((s.platform_object_id, s.date));
            if s.currency != company {
                continue;
            }
            let frozen = match mapping.get(&s.platform_object_id) {
                Some(c) => campaigns.closed(tx, *c).await?,
                None => false,
            };
            let changed = self
                .write_raw(
                    tx,
                    s.platform_object_id,
                    s.date,
                    (s.amount_minor, &s.currency, s.impressions, s.clicks),
                    run.id,
                    frozen,
                    now,
                )
                .await?;
            if changed {
                counts.days_changed += 1;
                touched.insert((s.platform_object_id, s.date));
            }
        }
        // 2. Days the platform no longer reports, inside the window this completion covers.
        let from = done
            .window_from
            .unwrap_or(run.window_from)
            .max(run.window_from);
        let to = done.window_to.unwrap_or(run.window_to).min(run.window_to);
        if from <= to {
            // Only the levels this read covered: an ad set that was not read is not "missing".
            let kinds: Vec<String> = if done.levels.is_empty() {
                vec!["campaign".to_owned(), "adset".to_owned()]
            } else {
                done.levels
                    .iter()
                    .map(|l| match l {
                        AdObjectKind::Campaign => "campaign".to_owned(),
                        AdObjectKind::Adset => "adset".to_owned(),
                    })
                    .collect()
            };
            for d in repo::current_days_in(tx, account.id, from, to, &kinds).await? {
                if seen.contains(&(d.platform_object_id, d.date))
                    || (d.amount_minor == 0 && d.impressions == 0 && d.clicks == 0)
                {
                    continue;
                }
                let frozen = match mapping.get(&d.platform_object_id) {
                    Some(c) => campaigns.closed(tx, *c).await?,
                    None => false,
                };
                let changed = self
                    .write_raw(
                        tx,
                        d.platform_object_id,
                        d.date,
                        (0, &d.currency, 0, 0),
                        run.id,
                        frozen,
                        now,
                    )
                    .await?;
                if changed {
                    counts.days_changed += 1;
                    touched.insert((d.platform_object_id, d.date));
                }
            }
        }
        // 3. Reach windows, versioned and never summed.
        for w in &done.reach {
            let Some(o) = repo::object_by_platform(tx, account.id, &w.object_id).await? else {
                continue;
            };
            let version = match repo::current_reach(tx, o.id, w.from, w.to).await? {
                Some((_, reach, approx)) if reach == w.reach && approx == w.approximate => continue,
                Some((v, _, _)) => v + 1,
                None => 1,
            };
            repo::write_reach(
                tx,
                o.id,
                w.from,
                w.to,
                version,
                w.reach,
                w.approximate,
                run.id,
                now,
            )
            .await?;
        }
        // 4. Objects mapped by the rules now bring their stored days along.
        for o in &newly_mapped {
            for d in repo::current_days_of(tx, *o).await? {
                touched.insert((d.platform_object_id, d.date));
            }
        }
        // 5. The spend entries.
        counts.entries_written = self
            .sync_entries(
                tx,
                cx,
                account,
                &company,
                Some(run.id),
                &touched,
                &mut campaigns,
            )
            .await?;
        repo::delete_stage(tx, run.id).await?;
        repo::finish_run(tx, run.id, "completed", None, counts, now).await?;
        super::emit::run_completed(&self.deps.events, tx, account, run, counts).await?;
        sqlx::query(
            "UPDATE campaigns.ad_account SET last_success_at = $2, updated_at = $2 WHERE id = $1",
        )
        .bind(account.id)
        .bind(now)
        .execute(&mut **tx)
        .await?;
        // A run that is read to the end clears the failures that kept it from running.
        if matches!(account.status.as_str(), "active") {
            if run.kind == "backfill" {
                tick::backfill_done(tx, account, run, now).await?;
            }
            for o in &newly_mapped {
                let campaign = mapping.get(o);
                let start = match campaign {
                    Some(c) => campaigns.get(tx, *c).await?.and_then(|r| r.start_date),
                    None => None,
                };
                // Older days of the object may exist at the platform: ask for them.
                let account_now = repo::account_by_id(tx, account.id, false)
                    .await?
                    .unwrap_or_else(|| account.clone());
                tick::request_mapping_window(tx, &account_now, start, now).await?;
            }
        }
        Ok(())
    }

    /// Writes the raw numbers of an object-day as a version when they differ from the current one.
    #[allow(clippy::too_many_arguments)]
    async fn write_raw(
        &self,
        tx: &mut Tx,
        object: Uuid,
        date: Date,
        (amount, currency, impressions, clicks): (i64, &str, i64, i64),
        run: Uuid,
        frozen: bool,
        now: Timestamp,
    ) -> Result<bool, Failure> {
        let version = match repo::current_day(tx, object, date).await? {
            None => 1,
            Some(cur)
                if cur.amount_minor == amount
                    && cur.currency == currency
                    && cur.impressions == impressions
                    && cur.clicks == clicks =>
            {
                return Ok(false);
            }
            Some(cur) => cur.version + 1,
        };
        repo::write_day_version(
            tx,
            object,
            date,
            version,
            amount,
            currency,
            impressions,
            clicks,
            run,
            frozen,
            now,
        )
        .await?;
        Ok(true)
    }

    /// Brings the imported entries of the touched object-days in line with the mapping and the
    /// current raw days. Returns how many entries were written (created, revised, moved or
    /// removed).
    #[allow(clippy::too_many_arguments)]
    async fn sync_entries(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        account: &AccountRow,
        company: &str,
        run: Option<Uuid>,
        touched: &BTreeSet<(Uuid, Date)>,
        campaigns: &mut Campaigns,
    ) -> Result<i64, Failure> {
        if touched.is_empty() {
            return Ok(0);
        }
        let mapping = repo::mappings_of(tx, account.id).await?;
        let dates: BTreeSet<Date> = touched.iter().map(|(_, d)| *d).collect();
        let dates: Vec<Date> = dates.into_iter().collect();
        let days = repo::current_days_on(tx, account.id, &dates).await?;
        let mut parents: HashMap<Uuid, Option<Uuid>> = HashMap::new();
        let raws: Vec<Raw> = days
            .iter()
            .filter_map(|(d, kind, parent)| {
                parents.insert(d.platform_object_id, *parent);
                Some(Raw {
                    object: d.platform_object_id,
                    kind: Kind::parse(kind)?,
                    parent: *parent,
                    date: d.date,
                    amount_minor: d.amount_minor,
                    currency: d.currency.clone(),
                })
            })
            .collect();
        // An ad set's day changes its campaign's remainder.
        let mut wanted: HashSet<(Uuid, Date)> = touched.iter().copied().collect();
        for (object, date) in touched {
            if let Some(Some(parent)) = parents.get(object) {
                wanted.insert((*parent, *date));
            } else if !parents.contains_key(object) {
                // An object with no current day (a stale touch): its parent is read from the row.
                if let Some(o) = repo::object_by_id(tx, *object).await?
                    && let Some(parent) = o.parent_id
                {
                    wanted.insert((parent, *date));
                }
            }
        }
        let eff = mapping::effective(&raws, &mapping, &wanted);
        let mut order: Vec<(Uuid, Date)> = wanted.into_iter().collect();
        // Campaign order first, so two promotions that touch the same campaigns lock them alike.
        order.sort_by_key(|(object, date)| {
            (
                eff.get(&(*object, *date)).map(|e| e.campaign),
                *object,
                *date,
            )
        });
        let mut written = 0;
        for (object, date) in order {
            let day = days
                .iter()
                .find(|(d, ..)| d.platform_object_id == object && d.date == date);
            written += self
                .sync_one(
                    tx,
                    cx,
                    account,
                    company,
                    run,
                    object,
                    date,
                    eff.get(&(object, date)),
                    day.map(|(d, ..)| d),
                    campaigns,
                )
                .await?;
        }
        Ok(written)
    }

    #[allow(clippy::too_many_arguments)]
    async fn sync_one(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        account: &AccountRow,
        company: &str,
        run: Option<Uuid>,
        object: Uuid,
        date: Date,
        desired: Option<&Effective>,
        day: Option<&DayRow>,
        campaigns: &mut Campaigns,
    ) -> Result<i64, Failure> {
        let now = cx.now();
        let key = repo::day_key(object, date);
        let existing = repo::entry_by_key(tx, &key).await?;
        let link = |entry: Option<Uuid>| day.map(|d| (d.id, entry));
        // The target campaign, when the object is mapped to one that exists.
        let target = match desired {
            Some(d) => campaigns
                .get(tx, d.campaign)
                .await?
                .cloned()
                .map(|c| (d.clone(), c)),
            None => None,
        };
        match (target, existing) {
            (None, None) => Ok(0),
            (None, Some(e)) => {
                // Unmapped now: the imported entry goes, unless its campaign is closed.
                let Some(old) = campaigns.get(tx, e.campaign_id).await?.cloned() else {
                    repo::delete_entry(tx, e.id).await?;
                    return Ok(1);
                };
                if require_open(&old).is_err() {
                    return Ok(0);
                }
                repo::delete_entry(tx, e.id).await?;
                self.emit(
                    tx,
                    "campaigns.spend.deleted",
                    &old,
                    &SpendDeletedV1 {
                        id: e.id,
                        imported_from: Some(account.platform.clone()),
                    },
                    facets(&old.status, &old.kind),
                )
                .await?;
                Ok(1)
            }
            (Some((d, campaign)), existing) => {
                if require_open(&campaign).is_err() {
                    return Ok(0);
                }
                if d.currency != company {
                    return Ok(0);
                }
                match existing {
                    None if d.amount_minor == 0 => Ok(0),
                    None => {
                        let id = Uuid::now_v7();
                        repo::insert_import_entry(
                            tx,
                            id,
                            campaign.id,
                            date,
                            d.amount_minor,
                            &d.currency,
                            channel_of(&account.platform),
                            run,
                            &key,
                            now,
                        )
                        .await?;
                        if let Some((day_id, _)) = link(Some(id)) {
                            repo::set_day_entry(tx, day_id, Some(id)).await?;
                        }
                        self.emit(
                            tx,
                            "campaigns.spend.recorded",
                            &campaign,
                            &SpendRecordedV1 {
                                id,
                                amount_minor: d.amount_minor,
                                currency: d.currency.clone(),
                                imported_from: Some(account.platform.clone()),
                            },
                            facets(&campaign.status, &campaign.kind),
                        )
                        .await?;
                        Ok(1)
                    }
                    Some(e) => {
                        let moved = e.campaign_id != campaign.id;
                        if moved {
                            let old = campaigns.get(tx, e.campaign_id).await?.cloned();
                            if old.as_ref().is_some_and(|o| require_open(o).is_err()) {
                                return Ok(0);
                            }
                        }
                        if !moved && e.amount_minor == d.amount_minor && e.currency == d.currency {
                            if let Some((day_id, _)) = link(Some(e.id)) {
                                repo::set_day_entry(tx, day_id, Some(e.id)).await?;
                            }
                            return Ok(0);
                        }
                        let mut history = e.history.clone();
                        if e.amount_minor != d.amount_minor {
                            history = push_history(
                                &history,
                                now,
                                &json!({"amount_minor": e.amount_minor}),
                                &json!({"amount_minor": d.amount_minor, "import_run": run}),
                            )?;
                        }
                        if moved {
                            history = push_history(
                                &history,
                                now,
                                &json!({"campaign": e.campaign_id}),
                                &json!({"campaign": campaign.id, "import_run": run}),
                            )?;
                        }
                        let version = next_version(e.version)?;
                        repo::update_import_entry(
                            tx,
                            e.id,
                            campaign.id,
                            d.amount_minor,
                            &history,
                            version,
                            run,
                            now,
                        )
                        .await?;
                        if let Some((day_id, _)) = link(Some(e.id)) {
                            repo::set_day_entry(tx, day_id, Some(e.id)).await?;
                        }
                        if moved {
                            if let Some(old) = campaigns.get(tx, e.campaign_id).await?.cloned() {
                                self.emit(
                                    tx,
                                    "campaigns.spend.deleted",
                                    &old,
                                    &SpendDeletedV1 {
                                        id: e.id,
                                        imported_from: Some(account.platform.clone()),
                                    },
                                    facets(&old.status, &old.kind),
                                )
                                .await?;
                            }
                            self.emit(
                                tx,
                                "campaigns.spend.recorded",
                                &campaign,
                                &SpendRecordedV1 {
                                    id: e.id,
                                    amount_minor: d.amount_minor,
                                    currency: d.currency.clone(),
                                    imported_from: Some(account.platform.clone()),
                                },
                                facets(&campaign.status, &campaign.kind),
                            )
                            .await?;
                        } else {
                            let mut changes = std::collections::BTreeMap::new();
                            changes.insert(
                                "amount_minor".to_owned(),
                                FieldChange {
                                    from: json!(e.amount_minor),
                                    to: json!(d.amount_minor),
                                },
                            );
                            self.emit(
                                tx,
                                "campaigns.spend.updated",
                                &campaign,
                                &SpendUpdatedV1 {
                                    id: e.id,
                                    changes,
                                    imported_from: Some(account.platform.clone()),
                                },
                                facets(&campaign.status, &campaign.kind),
                            )
                            .await?;
                        }
                        Ok(1)
                    }
                }
            }
        }
    }

    /// Handles a completion item (not a discovery) in the consumer's transaction.
    pub(crate) async fn report_completed(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        project: Uuid,
        done: &AdReportRunV1,
        notices: &mut Vec<Notice>,
    ) -> Result<(), Failure> {
        let now = cx.now();
        let Some(run) = repo::run_by_id(tx, done.run_id, true).await? else {
            return Ok(());
        };
        let Some(account) = repo::account_by_id(tx, run.ad_account_id, true).await? else {
            return Ok(());
        };
        let same = done.ad_account_id.as_deref() == Some(account.platform_account_id.as_str())
            && project_of(account.project_id) == project
            && account.platform == done.platform;
        if !same || !matches!(run.status.as_str(), "requested" | "running") {
            return Ok(());
        }
        if account.status == "off" {
            // Switched off meanwhile: no late result changes the account or the stored rows (M5).
            return fail_run(tx, run.id, "switched_off", now).await;
        }
        match done.outcome {
            AdRunOutcome::AccountUnavailable => {
                change_status(
                    &self.deps.events,
                    tx,
                    &account,
                    "unavailable",
                    "The platform says the account is not reachable",
                    now,
                    notices,
                )
                .await?;
                fail_run(tx, run.id, "account_unavailable", now).await
            }
            AdRunOutcome::NeedsSetup => {
                change_status(
                    &self.deps.events,
                    tx,
                    &account,
                    "needs_setup",
                    "The app or account needs setup at the platform",
                    now,
                    notices,
                )
                .await?;
                fail_run(tx, run.id, "needs_setup", now).await
            }
            AdRunOutcome::Partial => fail_run(tx, run.id, "partial", now).await,
            AdRunOutcome::Ok if !done.complete => fail_run(tx, run.id, "incomplete", now).await,
            AdRunOutcome::Ok if !done.access_confirmed => {
                fail_run(tx, run.id, "access_not_confirmed", now).await
            }
            AdRunOutcome::Ok => {
                self.promote_run(tx, cx, &run, &account, done, notices)
                    .await
            }
        }
    }

    /// Moves an object's mapping (`None` clears it) and carries its stored days to the campaign:
    /// the entries move, the campaign remainders follow. Needs edit rights on every campaign
    /// touched and refuses a closed one (`Closed`, 409) and a campaign of another project
    /// (`NotFound`). Creates the remap request for an `active` account.
    pub(crate) async fn map_object_in(
        &self,
        cx: &Ctx,
        object: Uuid,
        target: Option<&str>,
    ) -> Result<(), Failure> {
        self.enabled(cx)?;
        let (s, caller, target) = (self.clone(), cx.clone(), target.map(str::to_owned));
        crate::service::in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, target) = (s.clone(), caller.clone(), target.clone());
            Box::pin(async move { s.map_object_tx(tx, &cx, object, target.as_deref()).await })
        })
        .await
    }

    pub(crate) async fn map_object_tx(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        object: Uuid,
        target: Option<&str>,
    ) -> Result<(), Failure> {
        use wrapt_campaigns_api::CampaignsError;
        let now = cx.now();
        let o = repo::object_by_id(tx, object)
            .await?
            .ok_or(CampaignsError::NotFound)?;
        let account = repo::account_by_id(tx, o.ad_account_id, true)
            .await?
            .ok_or(CampaignsError::NotFound)?;
        // The campaign the object is mapped to now, and the one it moves to: edit rights on both.
        let current = repo::mappings_of(tx, account.id)
            .await?
            .get(&object)
            .copied();
        let old_how: Option<String> = sqlx::query_scalar(
            "SELECT how FROM campaigns.ad_mapping WHERE platform_object_id = $1",
        )
        .bind(object)
        .fetch_optional(&mut **tx)
        .await?;
        let old_row = match current {
            Some(old) => Some(self.writable(tx, cx, &old.to_string()).await?.0),
            None => None,
        };
        // An ad set's days come out of (or return to) its parent campaign's remainder: the
        // parent's campaign is affected too, so it needs the same rights and must be open.
        if let Some(parent) = o.parent_id
            && let Some(parent_campaign) = repo::mappings_of(tx, account.id)
                .await?
                .get(&parent)
                .copied()
            && Some(parent_campaign) != current
        {
            self.writable(tx, cx, &parent_campaign.to_string()).await?;
        }
        let new_row = match target {
            Some(key) => {
                let (row, _) = self.writable(tx, cx, key).await?;
                if project_of(row.project_id) != project_of(account.project_id) {
                    return Err(CampaignsError::NotFound.into());
                }
                Some(row)
            }
            None => None,
        };
        match &new_row {
            Some(row) => {
                repo::set_mapping(
                    tx,
                    object,
                    row.id,
                    "manual",
                    Some(cx.actor().user_id().as_uuid()),
                    now,
                )
                .await?;
            }
            None => repo::clear_mapping(tx, object, "unmapped").await?,
        }
        // The mapping changed when the campaign differs or a person now owns what a rule decided.
        let (old_key, new_key) = (
            old_row.as_ref().map(CampaignRow::key),
            new_row.as_ref().map(CampaignRow::key),
        );
        let moved = old_key != new_key;
        if let (Some(old), true) = (&old_row, moved) {
            self.emit_object_mapped(
                tx,
                &account,
                &o,
                old,
                "unmapped",
                None,
                old_key.as_deref(),
                new_key.as_deref(),
            )
            .await?;
        }
        if let Some(new) = &new_row
            && (moved || old_how.as_deref() != Some("manual"))
        {
            self.emit_object_mapped(
                tx,
                &account,
                &o,
                new,
                "mapped",
                Some("manual"),
                old_key.as_deref(),
                new_key.as_deref(),
            )
            .await?;
        }
        let company = self
            .company_currency(Some(project_of(account.project_id)))
            .await?;
        let mut touched: BTreeSet<(Uuid, Date)> = BTreeSet::new();
        for d in repo::current_days_of(tx, object).await? {
            touched.insert((object, d.date));
        }
        let mut campaigns = Campaigns::default();
        self.sync_entries(tx, cx, &account, &company, None, &touched, &mut campaigns)
            .await?;
        if account.status == "active"
            && let Some(row) = &new_row
        {
            tick::request_mapping_window(tx, &account, row.start_date, now).await?;
        }
        Ok(())
    }
}
