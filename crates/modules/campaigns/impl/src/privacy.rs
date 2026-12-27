//! The Campaigns C15 privacy handler and registry entry (ADR-0019, plan amendment A8).
//!
//! * **Contact records.** `lead_link` rows name a person by key (`P-n`), with the evidence of the
//!   touch. Erasure deletes every row of the subject's person keys, retracted ones included: a
//!   retraction is a decision about a lead, not a reason to keep who it was. Evidence of other
//!   people's rows that names the subject is redacted. A `self_report_alias` whose answer names
//!   the subject is deleted: an alias is only its free text, and a redacted answer would collide
//!   with its neighbours.
//! * **Owned text.** The campaign's description, audience, holdout definition (audience and note),
//!   `stop_note`, `paused_note`,
//!   not-trackable reason, links and assets and verdict (text and corrections); each goal's reason,
//!   secondary goals and guardrails; readout text and draft verdicts; each spend entry's note and
//!   history; the title copy in the task index and the replay record of applied proposals. The
//!   subject's name, email, handle and person references are replaced by `[erased]` through the
//!   platform [`Redactor`]. Redaction locks each row and redacts what is stored now; it advances the version of a campaign or spend entry it changes and emits no event.
//! * **Partners (plan amendment A5).** A partner is a person on a campaign. Erasing the person's
//!   key deletes the feedback of their partners, nulls `person_key`, wipes the partner's notes,
//!   outlet, address, access workspace and note, reach source, deliverable titles and addresses
//!   and every history detail, and removes the `partner_of` graph link; the row survives as
//!   "Erased partner" with its counts and its advanced version. The identifier-based redactor
//!   also runs over the same fields of every other partner row, their history and feedback.
//!   Find and export return those rows; a held campaign keeps them (`Retained`).
//! * **Attribution by id.** Owners, team members and authors are user ids of staff accounts: the
//!   campaigns are shared work and keep them. On `Delete` the subject's own `agent_action` rows
//!   (the audit of what agents did for them) are deleted.
//! * **Legal holds.** Rows that belong to a held campaign are skipped by `erase` and `expire` and
//!   reported `Retained`.
//! * `agent_request` (the replay record of an agent write; `actor_key` ends with the user id) is
//!   found and, on `Delete`, erased with the subject; it expires with the audit. `agent_first_write`
//!   holds a thread or loop reference and no person; it goes with its campaign.
//! * [`PrivacyHandler::expire`] runs the sweeper rule `campaigns.agent_action` (90 days).
//! * **Export.** Lead links of the subject's person keys, the subject's own authored records and the
//!   text that mentions them, each row with the ACL of its campaign.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, Row};
use uuid::Uuid;
use wrapt_authz::Visibility;
use wrapt_campaigns_api::PREFIX;
use wrapt_db::{Db, Tx};
use wrapt_graph::{EntityAcl, Graph};
use wrapt_privacy_api::{
    Category, CategoryUse, Cutoffs, Enforcement, EraseAction, EraseMode, EraseReport, ExpireReport,
    ExportBundle, ExportRow, ExportSection, Finding, LegalBasis, PrivacyCtx, PrivacyEntry,
    PrivacyError, PrivacyHandler, Redactor, Retention, RetentionRule, RowAcl, RowVisibility,
    SubjectIdentifiers,
};

use crate::merge_log::MERGE_MOVE_RULE;
use crate::{CampaignsDeps, SCHEMA};

/// The module name in the privacy registry.
pub const PRIVACY_MODULE: &str = wrapt_campaigns_api::MODULE;

const CAMPAIGN: &str = "campaigns.campaign";
const MEMBER: &str = "campaigns.campaign_member";
const GOAL: &str = "campaigns.goal";
const READOUT: &str = "campaigns.readout";
const TRACKED_LINK: &str = "campaigns.tracked_link";
const SPEND: &str = "campaigns.spend_entry";
const TASK_INDEX: &str = "campaigns.task_index";
const LEAD_LINK: &str = "campaigns.lead_link";
const ALIAS: &str = "campaigns.self_report_alias";
const UNMAPPED: &str = "campaigns.self_report_unmapped";
const PAUSE: &str = "campaigns.pause_period";
const PACING_STATE: &str = "campaigns.pacing_state";
const ERASED: &str = "campaigns.erased_person";
const REDIRECT: &str = "campaigns.person_redirect";
const PARTNER: &str = "campaigns.partner";
const PARTNER_EVENT: &str = "campaigns.partner_event";
const PARTNER_FEEDBACK: &str = "campaigns.partner_feedback";
const AGENT_ACTION: &str = "campaigns.agent_action";
const LEDGER: &str = "campaigns.apply_ledger";
const AGENT_REQUEST: &str = "campaigns.agent_request";
const AGENT_FIRST_WRITE: &str = "campaigns.agent_first_write";
const TEMPLATE: &str = "campaigns.template";
const PROCESSED: &str = "campaigns.processed_event";
const AD_ACCOUNT: &str = "campaigns.ad_account";
const PLATFORM_OBJECT: &str = "campaigns.platform_object";
const AD_MAPPING: &str = "campaigns.ad_mapping";
const AD_SPEND_DAY: &str = "campaigns.ad_spend_day";
const AD_STAGE_DAY: &str = "campaigns.ad_stage_day";
const AD_REACH_WINDOW: &str = "campaigns.ad_reach_window";
const IMPORT_RUN: &str = "campaigns.import_run";
const MERGE_MOVE: &str = "campaigns.merge_move";
const MERGED_STATE: &str = "campaigns.directory_merged_state";

const AGENT_ACTION_RULE: &str = "campaigns.agent_action";
const UNMAPPED_RULE: &str = "campaigns.self_report_unmapped";
/// The rule of the superseded versions of imported ad days.
const AD_SPEND_DAY_RULE: &str = "campaigns.ad_spend_day";
/// The rule of the superseded versions of imported reach windows.
const AD_REACH_WINDOW_RULE: &str = "campaigns.ad_reach_window";
/// Rows deleted per statement (one short transaction) by the ad history rules.
const HISTORY_BATCH: i64 = 5_000;
/// The most statements one ad history rule runs per sweep; the rest waits for the next one.
const HISTORY_ROUNDS: usize = 20;

/// Rows read per page of a scan.
const PAGE: i64 = 200;
/// The most pages one scan reads.
const MAX_PAGES: usize = 500;
/// Rows deleted per batch of an expiry.
const EXPIRE_BATCH: i64 = 500;
/// The most batches one `expire` call deletes; the rest wait for the next sweep.
const EXPIRE_BATCHES: usize = 20;

/// The registry entry: every table of the `campaigns` schema, the sweeper rules and the handler.
///
/// `spend_day_days` and `reach_window_days` are the platform's retention settings for the
/// superseded ad rows (0 keeps).
#[must_use]
pub fn privacy_entry(
    handler: Arc<CampaignsPrivacy>,
    spend_day_days: u32,
    reach_window_days: u32,
) -> PrivacyEntry {
    PrivacyEntry::new(PRIVACY_MODULE)
        .category(CategoryUse::new(
            Category::Work,
            "Plan, run and judge marketing campaigns: owners and teams, descriptions, goals, readouts, tracked links, manual spend and the index of their tasks",
            LegalBasis::LegitimateInterest,
            &[CAMPAIGN, MEMBER, GOAL, READOUT, TRACKED_LINK, SPEND, TASK_INDEX],
        ))
        .category(CategoryUse::new(
            Category::Contact,
            "Credit a lead to the campaign that touched them, with the evidence, map a free-text answer of a lead to a campaign, and keep the partners of a campaign (a person, their outlet, access, deliverables, history and feedback); answers that matched no campaign wait in a queue as normalised text and a count, never with a person",
            LegalBasis::LegitimateInterest,
            &[
                LEAD_LINK,
                ALIAS,
                UNMAPPED,
                PARTNER,
                PARTNER_EVENT,
                PARTNER_FEEDBACK,
                // What a merge of two people moved, with the before-images of the lead links and
                // partners it changed (a deleted partner whole, notes and outlet included): kept
                // 90 days so the merge can be undone; the erasure of either person deletes the
                // rows of the merge.
                MERGE_MOVE,
            ],
        ))
        .category(CategoryUse::new(
            Category::Staff,
            "Audit what an agent did for a person and remember which proposals were applied: ids, outcomes and the stored result of each application",
            LegalBasis::LegitimateInterest,
            &[
                AGENT_ACTION,
                LEDGER,
                // The replay record of an agent write: `actor_key` ends with the user id the agent
                // acted for. Erased with the person (`Delete`) and expired with the audit.
                AGENT_REQUEST,
                // Which agent first wrote to a campaign: a thread or loop reference, no person.
                AGENT_FIRST_WRITE,
            ],
        ))
        .not_personal(&[
            // Built-in type templates: configuration.
            TEMPLATE,
            // The plugin purge's quiesce row: a flag and a time.
            "campaigns.purge_fence",
            // Consumer bookkeeping: event ids only.
            PROCESSED,
            // Pauses and alert state: dates and labels of a campaign.
            PAUSE,
            PACING_STATE,
            // The erasure tombstone: only the key of a person already erased, kept so that a late
            // event writes nothing for them (plan CM3a decision 6).
            ERASED,
            // The merge redirects: two person keys and a date, no text; dropped for an erased
            // person (below).
            REDIRECT,
            // The ad-spend import (CM6a): ad accounts, their campaigns and ad sets, mappings, daily
            // numbers, reach and run counts. Company data from an ad platform; no person, no
            // audience, no token. `ad_mapping.created_by` is a staff user id (attribution by id).
            AD_ACCOUNT,
            PLATFORM_OBJECT,
            AD_MAPPING,
            AD_SPEND_DAY,
            AD_STAGE_DAY,
            AD_REACH_WINDOW,
            IMPORT_RUN,
            // The watermark of the directory merge reconciler: a cursor and a timestamp.
            MERGED_STATE,
        ])
        .rule(RetentionRule::new(
            AGENT_ACTION_RULE,
            Category::Staff,
            "the audit of agent writes, after the action",
            Retention::Days(90),
            Enforcement::Sweeper,
        ))
        .rule(RetentionRule::new(
            UNMAPPED_RULE,
            Category::Contact,
            "answers that matched no campaign, after the last time one was seen",
            Retention::Days(180),
            Enforcement::Sweeper,
        ))
        .rule(RetentionRule::new(
            MERGE_MOVE_RULE,
            Category::Contact,
            "the rows a merge of two people moved, folded, retracted or deleted, with their before-images; the rows of a held campaign stay",
            Retention::Days(90),
            Enforcement::Sweeper,
        ))
        // Superseded versions of imported ad days and reach windows: company data of the campaign
        // they are mapped to (`Work`, like the manual spend). Current rows are never touched, and
        // a row that belongs to a held campaign stays.
        .rule(RetentionRule::new(
            AD_SPEND_DAY_RULE,
            Category::Work,
            "superseded versions of imported ad days, after they were superseded; current versions and the rows of a held campaign stay",
            // `0` days keeps them: a `Days(0)` default would cut at `now`.
            Retention::days_or_keep(spend_day_days),
            Enforcement::Sweeper,
        ))
        .rule(RetentionRule::new(
            AD_REACH_WINDOW_RULE,
            Category::Work,
            "superseded versions of imported reach windows, after they were superseded; current versions and the rows of a held campaign stay",
            Retention::days_or_keep(reach_window_days),
            Enforcement::Sweeper,
        ))
        // The retention job runs while the plugin is disabled or in maintenance (ADR-0115 A2).
        .maintenance_jobs(&[crate::retention_logs::KIND])
        .handler(handler)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Text,
    Json,
}

/// A table of owned text: its primary key as an expression, the column that names its campaign
/// (none for a store that belongs to no campaign), and the columns that can hold the subject.
struct Store {
    name: &'static str,
    table: &'static str,
    pk: &'static str,
    campaign: Option<&'static str>,
    /// The row's version column, advanced when redaction changes the row so that an editor who
    /// read it before the erasure cannot write the erased text back.
    version: Option<&'static str>,
    columns: &'static [(&'static str, Kind)],
}

const STORES: &[Store] = &[
    Store {
        name: CAMPAIGN,
        table: "campaigns.campaign",
        pk: "id::text",
        campaign: Some("id"),
        version: Some("version"),
        columns: &[
            ("audience", Kind::Text),
            ("description", Kind::Json),
            ("verdict", Kind::Json),
            ("stop_note", Kind::Text),
            ("paused_note", Kind::Text),
            ("not_trackable_reason", Kind::Text),
            ("links", Kind::Json),
            ("holdout", Kind::Json),
        ],
    },
    Store {
        name: GOAL,
        table: "campaigns.goal",
        pk: "campaign_id::text || '/' || version::text",
        campaign: Some("campaign_id"),
        version: None,
        columns: &[
            ("reason", Kind::Text),
            ("secondary", Kind::Json),
            ("guardrails", Kind::Json),
        ],
    },
    Store {
        name: READOUT,
        table: "campaigns.readout",
        pk: "id::text",
        campaign: Some("campaign_id"),
        version: None,
        columns: &[("text", Kind::Json), ("draft_verdict", Kind::Json)],
    },
    Store {
        name: SPEND,
        table: "campaigns.spend_entry",
        pk: "id::text",
        campaign: Some("campaign_id"),
        version: Some("version"),
        columns: &[("note", Kind::Text), ("history", Kind::Json)],
    },
    Store {
        name: LEAD_LINK,
        table: "campaigns.lead_link",
        pk: "id::text",
        campaign: Some("campaign_id"),
        version: None,
        columns: &[("evidence", Kind::Json), ("retract_reason", Kind::Text)],
    },
    Store {
        name: TASK_INDEX,
        table: "campaigns.task_index",
        pk: "task_key",
        campaign: Some("campaign_id"),
        version: None,
        columns: &[("title", Kind::Text)],
    },
    Store {
        name: PARTNER,
        table: "campaigns.partner",
        pk: "id::text",
        campaign: Some("campaign_id"),
        version: Some("version"),
        columns: &[
            ("notes", Kind::Text),
            ("outlet", Kind::Text),
            ("outlet_url", Kind::Text),
            ("access", Kind::Json),
            ("reach", Kind::Json),
            ("deliverables", Kind::Json),
        ],
    },
    Store {
        name: PARTNER_EVENT,
        table: "campaigns.partner_event",
        pk: "id::text",
        campaign: Some("(SELECT p.campaign_id FROM campaigns.partner p WHERE p.id = partner_id)"),
        version: None,
        columns: &[("detail", Kind::Text)],
    },
    Store {
        name: PARTNER_FEEDBACK,
        table: "campaigns.partner_feedback",
        pk: "id::text",
        campaign: Some("campaign_id"),
        version: None,
        columns: &[("quote", Kind::Text), ("source", Kind::Text)],
    },
    Store {
        name: LEDGER,
        table: "campaigns.apply_ledger",
        pk: "proposal_id::text || '/' || operation",
        campaign: None,
        version: None,
        columns: &[("result", Kind::Json)],
    },
];

/// Campaigns' side of the C15 operations.
#[derive(Clone)]
pub struct CampaignsPrivacy {
    db: Db,
    graph: Graph,
}

impl std::fmt::Debug for CampaignsPrivacy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CampaignsPrivacy").finish_non_exhaustive()
    }
}

fn unavailable(error: impl std::fmt::Display) -> PrivacyError {
    // The cause is logged; it can name row content, so it is not repeated to the caller.
    tracing::error!(error = %error, "campaigns privacy store error");
    PrivacyError::Unavailable("the campaigns store is unavailable".to_owned())
}

fn authorize(cx: &PrivacyCtx) -> Result<(), PrivacyError> {
    if cx.ctx.principal().is_system() {
        Ok(())
    } else {
        Err(PrivacyError::Forbidden)
    }
}

fn count(n: i64) -> u64 {
    u64::try_from(n).unwrap_or(0)
}

/// Records `n` rows kept for a legal hold; nothing when none were.
fn keep(report: &mut EraseReport, store: &str, n: u64) {
    if n > 0 {
        report.add(store, retained(), n);
    }
}

fn retained() -> EraseAction {
    EraseAction::Retained {
        reason: "legal hold".to_owned(),
    }
}

/// The subject's identifiers as redaction needles, plus the patterns that select candidate rows.
struct Needles {
    redactor: Redactor,
    patterns: Vec<String>,
}

impl Needles {
    fn new(s: &SubjectIdentifiers) -> Result<Self, PrivacyError> {
        let redactor = Redactor::new(&s.normalized())?;
        let patterns = redactor.like_patterns();
        Ok(Self { redactor, patterns })
    }
}

/// One row of a scan: its key, its campaign, and the values of the store's columns as JSON.
struct Candidate {
    pk: String,
    campaign: Option<Uuid>,
    values: Vec<Value>,
}

impl Candidate {
    /// The values with the subject redacted; the columns that changed are listed.
    fn redacted(&self, store: &Store, n: &Needles) -> (Vec<Value>, Vec<usize>) {
        let mut values = self.values.clone();
        let mut changed = Vec::new();
        for (i, v) in values.iter_mut().enumerate() {
            if n.redactor.redact_json(v) {
                changed.push(i);
            }
        }
        debug_assert_eq!(values.len(), store.columns.len());
        (values, changed)
    }
}

/// The ACL an export row carries: the campaign's graph entity. An entity the graph no longer
/// knows is withheld from everyone.
fn acl_of(acls: &HashMap<Uuid, EntityAcl>, campaign: Uuid) -> RowAcl {
    match acls.get(&campaign) {
        Some(e) => RowAcl {
            visibility: match e.acl.visibility {
                Visibility::Org => RowVisibility::Org,
                Visibility::Restricted => RowVisibility::Restricted,
            },
            principals: e.acl.principals.clone(),
            data_classes: e.classes.iter().collect(),
            entity_id: Some(campaign),
        },
        None => RowAcl {
            visibility: RowVisibility::Restricted,
            principals: Vec::new(),
            data_classes: Vec::new(),
            entity_id: Some(campaign),
        },
    }
}

impl CampaignsPrivacy {
    /// A handler over the module's platform handles.
    #[must_use]
    pub fn new(deps: &CampaignsDeps) -> Self {
        Self {
            db: deps.db.clone(),
            graph: deps.graph.clone(),
        }
    }

    async fn begin(&self, cx: &PrivacyCtx) -> Result<Tx, PrivacyError> {
        authorize(cx)?;
        // Erasure and retention keep working while the purge fence is set (a failed purge leaves
        // the plugin in maintenance, ADR-0115): the transaction is marked exempt.
        let mut tx = Tx::begin(&self.db, SCHEMA, &cx.ctx)
            .await
            .map_err(unavailable)?;
        crate::fence::exempt(&mut tx).await.map_err(unavailable)?;
        Ok(tx)
    }

    /// One page of the rows of `store` that may name the subject, after `after`.
    async fn page(
        &self,
        tx: &mut Tx,
        store: &Store,
        n: &Needles,
        after: &str,
    ) -> Result<Vec<Candidate>, PrivacyError> {
        let selected: String = store
            .columns
            .iter()
            .enumerate()
            .map(|(i, (c, _))| format!(", to_jsonb({c}) AS c{i}"))
            .collect();
        let campaign = store
            .campaign
            .map_or("NULL::uuid".to_owned(), str::to_owned);
        let any: String = store
            .columns
            .iter()
            .map(|(c, _)| format!("{c}::text ILIKE ANY($1)"))
            .collect::<Vec<_>>()
            .join(" OR ");
        let sql = format!(
            "SELECT ({pk}) AS pk, {campaign} AS campaign{selected} FROM {table} \
             WHERE ({pk}) > $2 AND ({any}) ORDER BY ({pk}) LIMIT $3",
            pk = store.pk,
            table = store.table,
        );
        let rows = sqlx::query(AssertSqlSafe(sql))
            .bind(&n.patterns)
            .bind(after)
            .bind(PAGE)
            .fetch_all(&mut **tx)
            .await
            .map_err(unavailable)?;
        rows.iter()
            .map(|r| {
                let mut values = Vec::with_capacity(store.columns.len());
                for i in 0..store.columns.len() {
                    let v: Option<Value> =
                        r.try_get(format!("c{i}").as_str()).map_err(unavailable)?;
                    values.push(v.unwrap_or(Value::Null));
                }
                Ok(Candidate {
                    pk: r.try_get("pk").map_err(unavailable)?,
                    campaign: r.try_get("campaign").map_err(unavailable)?,
                    values,
                })
            })
            .collect()
    }

    /// Every row of `store` that names the subject, with the redacted values and which columns
    /// changed. The patterns select a superset: a row the redactor leaves alone is not returned.
    async fn scan(
        &self,
        tx: &mut Tx,
        store: &Store,
        n: &Needles,
    ) -> Result<Vec<(Candidate, Vec<Value>, Vec<usize>)>, PrivacyError> {
        let mut out = Vec::new();
        let mut after = String::new();
        for _ in 0..MAX_PAGES {
            let page = self.page(tx, store, n, &after).await?;
            let Some(last) = page.last().map(|c| c.pk.clone()) else {
                break;
            };
            let full = i64::try_from(page.len()).unwrap_or(0) == PAGE;
            for c in page {
                let (values, changed) = c.redacted(store, n);
                if !changed.is_empty() {
                    out.push((c, values, changed));
                }
            }
            if !full {
                break;
            }
            after = last;
        }
        Ok(out)
    }

    /// Redacts one row as it is stored now: the row is locked and its current values are
    /// redacted, not the ones the scan read, so a concurrent edit is never overwritten. Changes
    /// the row's version when it changes and writes no event. Returns whether the row changed.
    async fn write(
        &self,
        tx: &mut Tx,
        store: &Store,
        pk: &str,
        n: &Needles,
    ) -> Result<bool, PrivacyError> {
        let selected: Vec<String> = store
            .columns
            .iter()
            .enumerate()
            .map(|(i, (c, _))| format!("to_jsonb({c}) AS c{i}"))
            .collect();
        let sql = format!(
            "SELECT {} FROM {} WHERE ({}) = $1 FOR UPDATE",
            selected.join(", "),
            store.table,
            store.pk
        );
        let Some(row) = sqlx::query(AssertSqlSafe(sql))
            .bind(pk)
            .fetch_optional(&mut **tx)
            .await
            .map_err(unavailable)?
        else {
            return Ok(false);
        };
        let mut sets: Vec<(usize, Value)> = Vec::new();
        for i in 0..store.columns.len() {
            let current: Option<Value> =
                row.try_get(format!("c{i}").as_str()).map_err(unavailable)?;
            let mut value = current.unwrap_or(Value::Null);
            if n.redactor.redact_json(&mut value) {
                sets.push((i, value));
            }
        }
        if sets.is_empty() {
            return Ok(false);
        }
        let mut assignments: Vec<String> = sets
            .iter()
            .enumerate()
            .map(|(k, (i, _))| format!("{} = ${}", store.columns[*i].0, k + 2))
            .collect();
        if let Some(version) = store.version {
            assignments.push(format!("{version} = {version} + 1"));
        }
        let sql = format!(
            "UPDATE {} SET {} WHERE ({}) = $1",
            store.table,
            assignments.join(", "),
            store.pk
        );
        let mut q = sqlx::query(AssertSqlSafe(sql)).bind(pk.to_owned());
        for (i, value) in sets {
            q = match store.columns[i].1 {
                Kind::Json => q.bind(value),
                Kind::Text => q.bind(value.as_str().map(str::to_owned)),
            };
        }
        q.execute(&mut **tx).await.map_err(unavailable)?;
        Ok(true)
    }

    /// The person keys, normalized.
    fn person_keys(s: &SubjectIdentifiers) -> Vec<String> {
        s.normalized().person_refs
    }
}

#[async_trait]
impl PrivacyHandler for CampaignsPrivacy {
    fn module(&self) -> &'static str {
        PRIVACY_MODULE
    }

    async fn find(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<Vec<Finding>, PrivacyError> {
        let n = Needles::new(s)?;
        let keys = Self::person_keys(s);
        let mut tx = self.begin(cx).await?;
        let mut out = Vec::new();
        let mut push = |store: &str, relation: &str, n: i64| {
            if n > 0 {
                out.push(Finding {
                    store: store.to_owned(),
                    relation: relation.to_owned(),
                    count: count(n),
                });
            }
        };
        let leads: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM campaigns.lead_link WHERE person_key = ANY($1)",
        )
        .bind(&keys)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        push(LEAD_LINK, "person", leads);
        let moved: i64 =
            sqlx::query_scalar("SELECT count(*) FROM campaigns.merge_move WHERE person_keys && $1")
                .bind(&keys)
                .fetch_one(&mut *tx)
                .await
                .map_err(unavailable)?;
        push(MERGE_MOVE, "person", moved);
        let requests: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM campaigns.agent_request WHERE actor_key LIKE ANY($1)",
        )
        .bind(Self::actor_patterns(&s.user_ids))
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        push(AGENT_REQUEST, "actor", requests);
        let (partners, events, feedback): (i64, i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM campaigns.partner WHERE person_key = ANY($1)), \
             (SELECT count(*) FROM campaigns.partner_event e JOIN campaigns.partner p ON p.id = e.partner_id \
                WHERE p.person_key = ANY($1)), \
             (SELECT count(*) FROM campaigns.partner_feedback f JOIN campaigns.partner p ON p.id = f.partner_id \
                WHERE p.person_key = ANY($1))",
        )
        .bind(&keys)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        push(PARTNER, "person", partners);
        push(PARTNER_EVENT, "person", events);
        push(PARTNER_FEEDBACK, "person", feedback);
        let aliases = self.alias_rows(&mut tx, &n).await?.len();
        push(ALIAS, "text", i64::try_from(aliases).unwrap_or(0));
        let queued = self.unmapped_rows(&mut tx, &n).await?.len();
        push(UNMAPPED, "text", i64::try_from(queued).unwrap_or(0));
        let c: (i64, i64, i64, i64, i64, i64, i64) = sqlx::query_as(
            "SELECT \
             (SELECT count(*) FROM campaigns.campaign WHERE owner_id = ANY($1)), \
             (SELECT count(*) FROM campaigns.campaign WHERE created_by = ANY($1)), \
             (SELECT count(*) FROM campaigns.campaign_member WHERE user_id = ANY($1)), \
             (SELECT count(*) FROM campaigns.goal WHERE set_by = ANY($1)), \
             (SELECT count(*) FROM campaigns.readout WHERE author_id = ANY($1)), \
             (SELECT count(*) FROM campaigns.spend_entry WHERE created_by = ANY($1)), \
             (SELECT count(*) FROM campaigns.agent_action WHERE on_behalf_of = ANY($1))",
        )
        .bind(&s.user_ids)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        for (store, relation, v) in [
            (CAMPAIGN, "owner", c.0),
            (CAMPAIGN, "created_by", c.1),
            (MEMBER, "member", c.2),
            (GOAL, "set_by", c.3),
            (READOUT, "author", c.4),
            (SPEND, "created_by", c.5),
            (AGENT_ACTION, "on_behalf_of", c.6),
        ] {
            push(store, relation, v);
        }
        for store in STORES {
            let rows = self.scan(&mut tx, store, &n).await?;
            push(store.name, "text", i64::try_from(rows.len()).unwrap_or(0));
        }
        tx.rollback().await.map_err(unavailable)?;
        Ok(out)
    }

    async fn export(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<ExportBundle, PrivacyError> {
        let n = Needles::new(s)?;
        let keys = Self::person_keys(s);
        let mut tx = self.begin(cx).await?;
        let mut sections: Vec<(&str, Uuid, Value)> = Vec::new();
        // Lead links exported for their person key are not exported again for their text.
        let mut exported: BTreeSet<String> = BTreeSet::new();
        let key_of = |number: i64| format!("{PREFIX}-{number}");

        let rows = sqlx::query(
            "SELECT l.id, l.campaign_id, c.number, l.person_key, l.company_key, l.basis, l.models, \
                    l.evidence, l.created_at::text AS created_at, l.last_touch_at::text AS last_touch_at, \
                    l.retracted_at::text AS retracted_at, l.retract_reason \
             FROM campaigns.lead_link l JOIN campaigns.campaign c ON c.id = l.campaign_id \
             WHERE l.person_key = ANY($1) ORDER BY l.created_at, l.id",
        )
        .bind(&keys)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        for r in &rows {
            exported.insert(r.try_get::<Uuid, _>("id").map_err(unavailable)?.to_string());
            sections.push((
                LEAD_LINK,
                r.try_get("campaign_id").map_err(unavailable)?,
                json!({
                    "campaign": key_of(r.try_get("number").map_err(unavailable)?),
                    "person": r.try_get::<String, _>("person_key").map_err(unavailable)?,
                    "company": r.try_get::<Option<String>, _>("company_key").map_err(unavailable)?,
                    "basis": r.try_get::<String, _>("basis").map_err(unavailable)?,
                    "models": r.try_get::<Vec<String>, _>("models").map_err(unavailable)?,
                    "evidence": r.try_get::<Value, _>("evidence").map_err(unavailable)?,
                    "created_at": r.try_get::<String, _>("created_at").map_err(unavailable)?,
                    "last_touch_at": r.try_get::<Option<String>, _>("last_touch_at").map_err(unavailable)?,
                    "retracted_at": r.try_get::<Option<String>, _>("retracted_at").map_err(unavailable)?,
                    "retract_reason": r.try_get::<Option<String>, _>("retract_reason").map_err(unavailable)?,
                }),
            ));
        }
        // The subject's partner rows, their history and their feedback.
        let mut exported_partner: BTreeSet<(String, String)> = BTreeSet::new();
        let rows = sqlx::query(
            "SELECT p.id, p.campaign_id, c.number, p.stage, p.stage_since::text AS stage_since, \
                    p.outlet, p.outlet_url, p.notes, p.access, p.reach, p.deliverables, \
                    p.company_key, p.created_at::text AS created_at \
             FROM campaigns.partner p JOIN campaigns.campaign c ON c.id = p.campaign_id \
             WHERE p.person_key = ANY($1) ORDER BY p.created_at, p.id",
        )
        .bind(&keys)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        for r in &rows {
            let id: Uuid = r.try_get("id").map_err(unavailable)?;
            exported_partner.insert((PARTNER.to_owned(), id.to_string()));
            sections.push((
                PARTNER,
                r.try_get("campaign_id").map_err(unavailable)?,
                json!({
                    "campaign": key_of(r.try_get("number").map_err(unavailable)?),
                    "relation": "person",
                    "stage": r.try_get::<String, _>("stage").map_err(unavailable)?,
                    "stage_since": r.try_get::<String, _>("stage_since").map_err(unavailable)?,
                    "company": r.try_get::<Option<String>, _>("company_key").map_err(unavailable)?,
                    "outlet": r.try_get::<String, _>("outlet").map_err(unavailable)?,
                    "outlet_url": r.try_get::<Option<String>, _>("outlet_url").map_err(unavailable)?,
                    "notes": r.try_get::<String, _>("notes").map_err(unavailable)?,
                    "access": r.try_get::<Option<Value>, _>("access").map_err(unavailable)?,
                    "reach": r.try_get::<Option<Value>, _>("reach").map_err(unavailable)?,
                    "deliverables": r.try_get::<Value, _>("deliverables").map_err(unavailable)?,
                    "created_at": r.try_get::<String, _>("created_at").map_err(unavailable)?,
                }),
            ));
        }
        let rows = sqlx::query(
            "SELECT e.id, p.campaign_id, c.number, e.at::text AS at, e.kind, e.detail \
             FROM campaigns.partner_event e JOIN campaigns.partner p ON p.id = e.partner_id \
             JOIN campaigns.campaign c ON c.id = p.campaign_id \
             WHERE p.person_key = ANY($1) ORDER BY e.at, e.id",
        )
        .bind(&keys)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        for r in &rows {
            let id: Uuid = r.try_get("id").map_err(unavailable)?;
            exported_partner.insert((PARTNER_EVENT.to_owned(), id.to_string()));
            sections.push((
                PARTNER_EVENT,
                r.try_get("campaign_id").map_err(unavailable)?,
                json!({
                    "campaign": key_of(r.try_get("number").map_err(unavailable)?),
                    "relation": "person",
                    "at": r.try_get::<String, _>("at").map_err(unavailable)?,
                    "kind": r.try_get::<String, _>("kind").map_err(unavailable)?,
                    "detail": r.try_get::<String, _>("detail").map_err(unavailable)?,
                }),
            ));
        }
        let rows = sqlx::query(
            "SELECT f.id, f.campaign_id, c.number, f.quote, f.source, f.task_key, f.product_note_key, \
                    f.created_at::text AS created_at \
             FROM campaigns.partner_feedback f JOIN campaigns.partner p ON p.id = f.partner_id \
             JOIN campaigns.campaign c ON c.id = f.campaign_id \
             WHERE p.person_key = ANY($1) ORDER BY f.created_at, f.id",
        )
        .bind(&keys)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        for r in &rows {
            let id: Uuid = r.try_get("id").map_err(unavailable)?;
            exported_partner.insert((PARTNER_FEEDBACK.to_owned(), id.to_string()));
            sections.push((
                PARTNER_FEEDBACK,
                r.try_get("campaign_id").map_err(unavailable)?,
                json!({
                    "campaign": key_of(r.try_get("number").map_err(unavailable)?),
                    "relation": "person",
                    "quote": r.try_get::<String, _>("quote").map_err(unavailable)?,
                    "source": r.try_get::<String, _>("source").map_err(unavailable)?,
                    "task": r.try_get::<Option<String>, _>("task_key").map_err(unavailable)?,
                    "product_note": r.try_get::<Option<String>, _>("product_note_key").map_err(unavailable)?,
                    "created_at": r.try_get::<String, _>("created_at").map_err(unavailable)?,
                }),
            ));
        }
        let rows = sqlx::query(
            "SELECT c.id, c.number, c.name, c.status, c.created_at::text AS created_at, \
                    (c.owner_id = ANY($1)) AS owner, (c.created_by = ANY($1)) AS creator \
             FROM campaigns.campaign c WHERE c.owner_id = ANY($1) OR c.created_by = ANY($1) \
                OR EXISTS (SELECT 1 FROM campaigns.campaign_member m \
                           WHERE m.campaign_id = c.id AND m.user_id = ANY($1)) \
             ORDER BY c.created_at, c.id",
        )
        .bind(&s.user_ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        for r in &rows {
            let owner: bool = r.try_get("owner").map_err(unavailable)?;
            let creator: bool = r.try_get("creator").map_err(unavailable)?;
            sections.push((
                CAMPAIGN,
                r.try_get("id").map_err(unavailable)?,
                json!({
                    "ref": key_of(r.try_get("number").map_err(unavailable)?),
                    "name": r.try_get::<String, _>("name").map_err(unavailable)?,
                    "status": r.try_get::<String, _>("status").map_err(unavailable)?,
                    "created_at": r.try_get::<String, _>("created_at").map_err(unavailable)?,
                    "relation": if owner { "owner" } else if creator { "creator" } else { "team" },
                }),
            ));
        }
        // The text that names the subject, as it stands before an erasure.
        for store in STORES {
            for (c, _, changed) in self.scan(&mut tx, store, &n).await? {
                let Some(campaign) = c.campaign else {
                    continue;
                };
                if store.name == LEAD_LINK && exported.contains(&c.pk) {
                    continue;
                }
                if exported_partner.contains(&(store.name.to_owned(), c.pk.clone())) {
                    continue;
                }
                let fields: serde_json::Map<String, Value> = changed
                    .iter()
                    .map(|&i| (store.columns[i].0.to_owned(), c.values[i].clone()))
                    .collect();
                sections.push((
                    store.name,
                    campaign,
                    json!({"row": c.pk, "relation": "text", "fields": fields}),
                ));
            }
        }
        // Queued answers belong to no campaign: administrators read them.
        let queued: Vec<ExportRow> = self
            .unmapped_rows(&mut tx, &n)
            .await?
            .into_iter()
            .map(|(answer, count)| ExportRow {
                acl: None,
                data: json!({"answer": answer, "count": count, "relation": "text"}),
            })
            .collect();
        let ids: Vec<Uuid> = sections
            .iter()
            .map(|(_, id, _)| *id)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let acls = self
            .graph
            .entity_acl_any(&mut tx, &ids)
            .await
            .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;

        let mut bundle = ExportBundle::new(PRIVACY_MODULE);
        let mut by_store: Vec<(&str, Vec<ExportRow>)> = Vec::new();
        for (store, campaign, data) in sections {
            let row = ExportRow {
                acl: Some(acl_of(&acls, campaign)),
                data,
            };
            match by_store.iter_mut().find(|(s, _)| *s == store) {
                Some((_, rows)) => rows.push(row),
                None => by_store.push((store, vec![row])),
            }
        }
        for (store, rows) in by_store {
            bundle.sections.push(ExportSection {
                store: store.to_owned(),
                rows,
            });
        }
        if !queued.is_empty() {
            bundle.sections.push(ExportSection {
                store: UNMAPPED.to_owned(),
                rows: queued,
            });
        }
        Ok(bundle)
    }

    async fn erase(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
        mode: EraseMode,
    ) -> Result<EraseReport, PrivacyError> {
        authorize(cx)?;
        let n = Needles::new(s)?;
        let keys = Self::person_keys(s);
        let held: Vec<Uuid> = cx.holds.iter().collect();
        let mut report = EraseReport::new();

        // The subject's lead links, retracted ones included.
        let mut tx = self.begin(cx).await?;
        // The same per-person locks the lead writers take, in key order: a writer that holds one
        // commits first and is deleted below; one that comes after sees the tombstone.
        let mut ordered = keys.clone();
        ordered.sort();
        ordered.dedup();
        for key in &ordered {
            crate::lead_repo::lock_person(&mut tx, key)
                .await
                .map_err(|_| unavailable("lock"))?;
        }
        let deleted = sqlx::query(
            "DELETE FROM campaigns.lead_link WHERE person_key = ANY($1) AND campaign_id <> ALL($2)",
        )
        .bind(&keys)
        .bind(&held)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?
        .rows_affected();
        report.add(LEAD_LINK, EraseAction::Deleted, deleted);
        let kept: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM campaigns.lead_link WHERE person_key = ANY($1) AND campaign_id = ANY($2)",
        )
        .bind(&keys)
        .bind(&held)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        keep(&mut report, LEAD_LINK, count(kept));

        // The tombstone: a late or replayed event for this person writes nothing (decision 6).
        // It is written whatever the holds say, as it carries no data.
        sqlx::query(
            "INSERT INTO campaigns.erased_person (person_key, erased_at) \
             SELECT k, $2 FROM unnest($1::text[]) AS k ON CONFLICT DO NOTHING",
        )
        .bind(&keys)
        .bind(cx.ctx.now())
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;

        // The merge redirects that name the subject's keys.
        sqlx::query(
            "DELETE FROM campaigns.person_redirect WHERE loser_key = ANY($1) OR winner_key = ANY($1)",
        )
        .bind(&keys)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;

        // The log of the merges that moved the subject's rows: it holds the whole of a deleted
        // partner (notes, outlet) and the evidence of lead links, so it goes with the person,
        // except where a legal hold covers the campaign.
        let logged = sqlx::query(
            "DELETE FROM campaigns.merge_move WHERE person_keys && $1 \
             AND (campaign_id IS NULL OR campaign_id <> ALL($2))",
        )
        .bind(&keys)
        .bind(&held)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?
        .rows_affected();
        report.add(MERGE_MOVE, EraseAction::Deleted, logged);
        let kept: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM campaigns.merge_move WHERE person_keys && $1 AND campaign_id = ANY($2)",
        )
        .bind(&keys)
        .bind(&held)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        keep(&mut report, MERGE_MOVE, count(kept));

        // Queued answers that name the subject.
        let mut queued = 0_u64;
        for (answer, _) in self.unmapped_rows(&mut tx, &n).await? {
            queued += sqlx::query("DELETE FROM campaigns.self_report_unmapped WHERE answer = $1")
                .bind(&answer)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?
                .rows_affected();
        }
        report.add(UNMAPPED, EraseAction::Deleted, queued);

        // Aliases whose answer names the subject.
        let mut dropped = 0_u64;
        let mut alias_held = 0_u64;
        for (answer, campaign) in self.alias_rows(&mut tx, &n).await? {
            if held.contains(&campaign) {
                alias_held += 1;
                continue;
            }
            dropped += sqlx::query(
                "DELETE FROM campaigns.self_report_alias WHERE answer = $1 AND campaign_id = $2",
            )
            .bind(&answer)
            .bind(campaign)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?
            .rows_affected();
        }
        report.add(ALIAS, EraseAction::Deleted, dropped);
        keep(&mut report, ALIAS, alias_held);

        // The subject's own partners, before the generic redaction.
        self.erase_partners(&mut tx, &keys, &held, &mut report)
            .await?;

        // The text stores.
        for store in STORES {
            let mut redacted = 0_u64;
            let mut skipped = 0_u64;
            for (c, _, _) in self.scan(&mut tx, store, &n).await? {
                if c.campaign.is_some_and(|id| held.contains(&id)) {
                    skipped += 1;
                    continue;
                }
                if self.write(&mut tx, store, &c.pk, &n).await? {
                    redacted += 1;
                }
            }
            report.add(store.name, EraseAction::Redacted, redacted);
            keep(&mut report, store.name, skipped);
        }

        // The audit of what agents did for the subject.
        if mode == EraseMode::Delete && !s.user_ids.is_empty() {
            let deleted = sqlx::query(
                "DELETE FROM campaigns.agent_action WHERE on_behalf_of = ANY($1) \
                 AND (campaign_id IS NULL OR campaign_id <> ALL($2))",
            )
            .bind(&s.user_ids)
            .bind(&held)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?
            .rows_affected();
            report.add(AGENT_ACTION, EraseAction::Deleted, deleted);
            let requests =
                sqlx::query("DELETE FROM campaigns.agent_request WHERE actor_key LIKE ANY($1)")
                    .bind(Self::actor_patterns(&s.user_ids))
                    .execute(&mut *tx)
                    .await
                    .map_err(unavailable)?
                    .rows_affected();
            report.add(AGENT_REQUEST, EraseAction::Deleted, requests);
            let kept: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM campaigns.agent_action WHERE on_behalf_of = ANY($1) \
                 AND campaign_id = ANY($2)",
            )
            .bind(&s.user_ids)
            .bind(&held)
            .fetch_one(&mut *tx)
            .await
            .map_err(unavailable)?;
            keep(&mut report, AGENT_ACTION, count(kept));
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(report)
    }

    async fn expire(
        &self,
        cx: &PrivacyCtx,
        cutoffs: &Cutoffs,
    ) -> Result<ExpireReport, PrivacyError> {
        authorize(cx)?;
        let mut report = ExpireReport::new();
        let held: Vec<Uuid> = cutoffs.holds.iter().collect();
        if let Some(before) = cutoffs.cutoff(AGENT_ACTION_RULE) {
            let mut total = 0_u64;
            for _ in 0..EXPIRE_BATCHES {
                let mut tx = self.begin(cx).await?;
                let done = sqlx::query(
                    "DELETE FROM campaigns.agent_action WHERE id IN ( \
                       SELECT id FROM campaigns.agent_action \
                       WHERE created_at < $1 AND (campaign_id IS NULL OR campaign_id <> ALL($3)) \
                       ORDER BY created_at, id LIMIT $2 FOR UPDATE SKIP LOCKED)",
                )
                .bind(before)
                .bind(EXPIRE_BATCH)
                .bind(&held)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?
                .rows_affected();
                tx.commit().await.map_err(unavailable)?;
                total += done;
                if done < u64::try_from(EXPIRE_BATCH).unwrap_or(u64::MAX) {
                    break;
                }
            }
            report.add(AGENT_ACTION_RULE, AGENT_ACTION, total);
            // The replay ledger of the agent write tools (plan amendment A7) expires with it; its
            // rows are only read within a retry's lifetime.
            let mut tx = self.begin(cx).await?;
            sqlx::query("DELETE FROM campaigns.agent_request WHERE created_at < $1")
                .bind(before)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
            tx.commit().await.map_err(unavailable)?;
        }
        if let Some(before) = cutoffs.cutoff(MERGE_MOVE_RULE) {
            let mut total = 0_u64;
            for _ in 0..EXPIRE_BATCHES {
                let mut tx = self.begin(cx).await?;
                let done = sqlx::query(
                    "DELETE FROM campaigns.merge_move m USING ( \
                       SELECT merge_record_id, table_name, row_id FROM campaigns.merge_move \
                       WHERE at < $1 AND (campaign_id IS NULL OR campaign_id <> ALL($3)) \
                       ORDER BY at LIMIT $2 FOR UPDATE SKIP LOCKED) due \
                     WHERE m.merge_record_id = due.merge_record_id \
                       AND m.table_name = due.table_name AND m.row_id = due.row_id",
                )
                .bind(before)
                .bind(EXPIRE_BATCH)
                .bind(&held)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?
                .rows_affected();
                tx.commit().await.map_err(unavailable)?;
                total += done;
                if done < u64::try_from(EXPIRE_BATCH).unwrap_or(u64::MAX) {
                    break;
                }
            }
            report.add(MERGE_MOVE_RULE, MERGE_MOVE, total);
        }
        if let Some(before) = cutoffs.cutoff(UNMAPPED_RULE) {
            let mut tx = self.begin(cx).await?;
            let done =
                sqlx::query("DELETE FROM campaigns.self_report_unmapped WHERE last_seen_at < $1")
                    .bind(before)
                    .execute(&mut *tx)
                    .await
                    .map_err(unavailable)?
                    .rows_affected();
            tx.commit().await.map_err(unavailable)?;
            report.add(UNMAPPED_RULE, UNMAPPED, done);
        }
        if let Some(before) = cutoffs.cutoff(AD_SPEND_DAY_RULE) {
            let done = self
                .delete_superseded(cx, SUPERSEDED_SPEND_DAYS, before, &held)
                .await?;
            report.add(AD_SPEND_DAY_RULE, AD_SPEND_DAY, done);
        }
        if let Some(before) = cutoffs.cutoff(AD_REACH_WINDOW_RULE) {
            let done = self
                .delete_superseded(cx, SUPERSEDED_REACH_WINDOWS, before, &held)
                .await?;
            report.add(AD_REACH_WINDOW_RULE, AD_REACH_WINDOW, done);
        }
        Ok(report)
    }
}

/// Superseded versions of imported ad days: `$1` cutoff on `superseded_at`, `$2` batch size, `$3`
/// held campaign ids. Current rows (`superseded_at IS NULL`) never match. A row belongs to a
/// held campaign through its spend entry, or through the mapping of its platform object or of
/// that object's parent (an ad set follows its campaign); both links are checked, because a
/// mapping can move after a day was promoted.
const SUPERSEDED_SPEND_DAYS: &str = "DELETE FROM campaigns.ad_spend_day WHERE id IN ( \
     SELECT d.id FROM campaigns.ad_spend_day d \
     WHERE d.superseded_at IS NOT NULL AND d.superseded_at < $1 \
       AND NOT EXISTS (SELECT 1 FROM campaigns.spend_entry s \
                       WHERE s.id = d.spend_entry_id AND s.campaign_id = ANY($3)) \
       AND NOT EXISTS (SELECT 1 FROM campaigns.platform_object po \
                       JOIN campaigns.ad_mapping m ON m.platform_object_id IN (po.id, po.parent_id) \
                       WHERE po.id = d.platform_object_id AND m.campaign_id = ANY($3)) \
     ORDER BY d.superseded_at, d.id LIMIT $2 FOR UPDATE OF d SKIP LOCKED)";

/// Superseded versions of imported reach windows: the same parameters and the same ownership
/// through the mapping (a reach window has no spend entry).
const SUPERSEDED_REACH_WINDOWS: &str = "DELETE FROM campaigns.ad_reach_window WHERE id IN ( \
     SELECT w.id FROM campaigns.ad_reach_window w \
     WHERE w.superseded_at IS NOT NULL AND w.superseded_at < $1 \
       AND NOT EXISTS (SELECT 1 FROM campaigns.platform_object po \
                       JOIN campaigns.ad_mapping m ON m.platform_object_id IN (po.id, po.parent_id) \
                       WHERE po.id = w.platform_object_id AND m.campaign_id = ANY($3)) \
     ORDER BY w.superseded_at, w.id LIMIT $2 FOR UPDATE OF w SKIP LOCKED)";

impl CampaignsPrivacy {
    /// Runs `sql` ([`SUPERSEDED_SPEND_DAYS`] or [`SUPERSEDED_REACH_WINDOWS`]) in short
    /// transactions until a batch deletes fewer rows than [`HISTORY_BATCH`] or
    /// [`HISTORY_ROUNDS`] ran; returns the total. The transactions come from [`Self::begin`], so
    /// the purge fence does not stop retention.
    async fn delete_superseded(
        &self,
        cx: &PrivacyCtx,
        sql: &'static str,
        before: wrapt_core::Timestamp,
        held: &[Uuid],
    ) -> Result<u64, PrivacyError> {
        let mut total = 0_u64;
        for _ in 0..HISTORY_ROUNDS {
            let mut tx = self.begin(cx).await?;
            let done = sqlx::query(sql)
                .bind(before)
                .bind(HISTORY_BATCH)
                .bind(held)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?
                .rows_affected();
            tx.commit().await.map_err(unavailable)?;
            total += done;
            if done < u64::try_from(HISTORY_BATCH).unwrap_or(u64::MAX) {
                break;
            }
        }
        Ok(total)
    }

    /// `LIKE` patterns that select the replay records of agents acting for these users.
    fn actor_patterns(user_ids: &[Uuid]) -> Vec<String> {
        user_ids.iter().map(|id| format!("%:{id}")).collect()
    }

    /// The queued answers that name the subject: `(answer, count)`.
    async fn unmapped_rows(
        &self,
        tx: &mut Tx,
        n: &Needles,
    ) -> Result<Vec<(String, i64)>, PrivacyError> {
        let rows: Vec<(String, i64)> = sqlx::query_as(
            "SELECT answer, count FROM campaigns.self_report_unmapped \
             WHERE answer ILIKE ANY($1) ORDER BY answer",
        )
        .bind(&n.patterns)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
        Ok(rows
            .into_iter()
            .filter(|(answer, _)| n.redactor.matches(answer))
            .collect())
    }

    /// Anonymises the partners of the subject's person keys (amendment A5): their feedback is
    /// deleted, their text and history details are wiped, `person_key` is nulled, the version
    /// advances and the `partner_of` link goes. A held campaign's partners are kept.
    async fn erase_partners(
        &self,
        tx: &mut Tx,
        keys: &[String],
        held: &[Uuid],
        report: &mut EraseReport,
    ) -> Result<(), PrivacyError> {
        let rows: Vec<(Uuid, Uuid, String)> = sqlx::query_as(
            "SELECT id, campaign_id, person_key FROM campaigns.partner \
             WHERE person_key = ANY($1) ORDER BY id FOR UPDATE",
        )
        .bind(keys)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
        let (mut wiped, mut events, mut feedback, mut kept) = (0_u64, 0_u64, 0_u64, 0_u64);
        for (id, campaign, person) in rows {
            if held.contains(&campaign) {
                kept += 1;
                continue;
            }
            feedback += sqlx::query("DELETE FROM campaigns.partner_feedback WHERE partner_id = $1")
                .bind(id)
                .execute(&mut **tx)
                .await
                .map_err(unavailable)?
                .rows_affected();
            events += sqlx::query(
                "UPDATE campaigns.partner_event SET detail = '' WHERE partner_id = $1 AND detail <> ''",
            )
            .bind(id)
            .execute(&mut **tx)
            .await
            .map_err(unavailable)?
            .rows_affected();
            wiped += sqlx::query(
                "UPDATE campaigns.partner SET person_key = NULL, notes = '', outlet = '', \
                 outlet_url = NULL, \
                 access = CASE WHEN access IS NULL THEN NULL \
                     ELSE jsonb_set(jsonb_set(access, '{workspace}', '\"\"'), '{note}', '\"\"') END, \
                 reach = CASE WHEN reach IS NULL THEN NULL \
                     ELSE jsonb_set(reach, '{source}', '\"[erased]\"') END, \
                 deliverables = (SELECT coalesce(jsonb_agg( \
                     jsonb_set(jsonb_set(d, '{title}', '\"[erased]\"'), '{url}', 'null') \
                     ORDER BY n), '[]'::jsonb) \
                     FROM jsonb_array_elements(deliverables) WITH ORDINALITY AS t(d, n)), \
                 version = version + 1 \
                 WHERE id = $1",
            )
            .bind(id)
            .execute(&mut **tx)
            .await
            .map_err(unavailable)?
            .rows_affected();
            // The graph link of the person to the campaign.
            if let Some(entity) = crate::partner_repo::person_entity(&self.graph, tx, &person)
                .await
                .map_err(|_| unavailable("graph entity"))?
            {
                let key = wrapt_graph::LinkKey {
                    from: entity,
                    to: campaign,
                    kind: "partner_of".to_owned(),
                    source: wrapt_graph::LinkSource::System,
                    anchor: None,
                };
                match self
                    .graph
                    .unlink(tx, wrapt_graph::Access::System, key)
                    .await
                {
                    Ok(_)
                    | Err(
                        wrapt_graph::GraphError::NotFound
                        | wrapt_graph::GraphError::InvalidState(_),
                    ) => {}
                    Err(e) => return Err(unavailable(e)),
                }
            }
        }
        report.add(PARTNER_FEEDBACK, EraseAction::Deleted, feedback);
        report.add(PARTNER_EVENT, EraseAction::Redacted, events);
        report.add(PARTNER, EraseAction::Redacted, wiped);
        keep(report, PARTNER, kept);
        Ok(())
    }

    /// The aliases whose answer names the subject: `(answer, campaign)`.
    async fn alias_rows(
        &self,
        tx: &mut Tx,
        n: &Needles,
    ) -> Result<Vec<(String, Uuid)>, PrivacyError> {
        let rows: Vec<(String, Uuid)> = sqlx::query_as(
            "SELECT answer, campaign_id FROM campaigns.self_report_alias \
             WHERE answer ILIKE ANY($1) ORDER BY answer, campaign_id",
        )
        .bind(&n.patterns)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
        Ok(rows
            .into_iter()
            .filter(|(answer, _)| n.redactor.matches(answer))
            .collect())
    }
}
