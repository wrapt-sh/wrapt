//! Company merge (CC6 D1 to D9, ADR-0082 "Merge"): preview, preconditions, field choices with
//! provenance, every move of D5, the deal conflicts of D6, the merge record of D8 and the event
//! of D7. One CRM transaction: the two company rows, then the open deals, then the moves, then
//! `Graph::merge` (CRM rows before graph rows, D3).
//!
//! The moves, the merge record and the redirects are written as helpers on [`Moved`] and
//! free functions over the loser and survivor ids, so the person merge reuses them.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_authz::{Action, require_admin};
use wrapt_core::{Ctx, Version};
use wrapt_crm_api::{
    AccountRef, COMPANY, Company, CompanyMergedV1, CrmError, CustomFieldDefinition, DEAL,
    DealConflict, DealRef, DealSummary, DealSurvivor, EntityRef, FieldChange, FieldEntity,
    MergeBlocked, MergeCompany, MergeFieldDiff, MergeMoves, MergePreview, MergeSide,
    MergedCompanyRef, MergedDeal,
};
use wrapt_db::Tx;
use wrapt_directory_api::EntityKind;

use super::timeline::Refresh;
use super::unmerge::{Kind, Recorder};
use super::{
    Failure, Service, acl_snapshot, companies, custom, diff, in_tx, invalid, is_agent,
    next_version, unavailable, view,
};
use crate::directory::mirror;
use crate::repo::{self, CompanyRow, DealRow, Which};

/// The core fields a company merge can choose per field; custom values are `custom.<key>`.
const CORE_FIELDS: [&str; 5] = ["name", "website", "owner_id", "source", "relationship"];

/// The transaction-level advisory lock that orders merges against C15 erasure.
/// Person and company merges hold it shared from their first statement; erasure holds it
/// exclusive before it resolves the identity, so identity discovery, snapshot collection and
/// identifier tombstoning see every committed merge and no merge starts until erasure commits.
/// The plugin purge's row-changing transactions hold it shared too (the final one exclusive), so
/// an erasure never runs beside one. The key lives in the Directory's contract
/// ([`wrapt_directory_api::MERGE_ERASURE_LOCK`], which lists every holder): the Directory's
/// `purge_source` and its own erasure take it too.
pub(crate) use wrapt_directory_api::MERGE_ERASURE_LOCK;

/// Takes the shared side of [`MERGE_ERASURE_LOCK`], bounded by the statement timeout set before.
pub(crate) async fn lock_merge_shared(tx: &mut Tx) -> Result<(), Failure> {
    sqlx::query("SELECT pg_advisory_xact_lock_shared($1)")
        .bind(MERGE_ERASURE_LOCK)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Takes the advisory lock of one Directory merge record for the rest of the transaction: the
/// CRM's apply of that merge and its undo never run at the same time, and an apply re-checks the
/// undo state after it holds the lock.
pub(crate) async fn lock_merge_record(tx: &mut Tx, record: Uuid) -> Result<(), Failure> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("crm.directory_merge:{record}"))
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// A lock cycle that survived the retries, or a wait that outlasted even the merge timeout, is
/// a conflict the caller retries, not an outage (ADR-0008).
pub(crate) fn retryable<T>(outcome: Result<T, Failure>) -> Result<T, Failure> {
    match outcome {
        Err(Failure::Db(e))
            if e.is_transient_conflict()
                || matches!(
                    e,
                    wrapt_db::DbError::Unavailable {
                        reason: wrapt_db::Unavailable::StatementTimeout,
                        ..
                    }
                ) =>
        {
            Err(CrmError::Conflict { existing: None }.into())
        }
        other => other,
    }
}

/// Ids moved per table, kept in `crm.merge_record.moved` (D8).
#[derive(Debug, Default)]
pub(crate) struct Moved(Map<String, Value>);

impl Moved {
    /// Lists `ids` under `table`.
    pub(crate) fn add<T: ToString>(&mut self, table: &str, ids: impl IntoIterator<Item = T>) {
        let list: Vec<Value> = ids
            .into_iter()
            .map(|i| Value::String(i.to_string()))
            .collect();
        if !list.is_empty() {
            self.0.insert(table.to_owned(), Value::Array(list));
        }
    }

    /// What undoing the merge needs (`format` 2, see `unmerge`): the changed groups' rows before
    /// and after, and the graph trail of every folded deal. Every other key stays as it was, for
    /// the previous release, which reads them.
    pub(crate) fn set_undo(
        &mut self,
        before: Map<String, Value>,
        after: Map<String, Value>,
        deal_graph: Vec<Value>,
    ) {
        self.0.insert("format".to_owned(), json!(2));
        self.0.insert("before".to_owned(), Value::Object(before));
        self.0.insert("after".to_owned(), Value::Object(after));
        if !deal_graph.is_empty() {
            self.0
                .insert("deal_graph".to_owned(), Value::Array(deal_graph));
        }
    }

    pub(crate) fn into_value(self) -> Value {
        Value::Object(self.0)
    }
}

/// A refusal the preview shows and the merge turns into an error (D2).
#[derive(Debug, Clone)]
pub(crate) struct Blocked {
    pub(crate) code: &'static str,
    pub(crate) message: &'static str,
    /// The merged row that caused `already_merged`.
    pub(crate) merged: Option<Uuid>,
}

/// The two company rows of a merge, read and locked, and whether the merge is refused.
pub(crate) struct Planned {
    pub(crate) loser: CompanyRow,
    pub(crate) survivor: CompanyRow,
    pub(crate) blocked: Option<Blocked>,
}

/// Who started a merge of the CRM's rows.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Via {
    /// The CRM's endpoint (or an approved proposal): the merge runs in the Directory from the
    /// CRM's transaction, under this merge record id.
    Endpoint(Uuid),
    /// The Directory, which already merged under this record id.
    /// `primary_email_from_loser` is the administrator's choice of the loser's primary email.
    Directory {
        record: Uuid,
        primary_email_from_loser: bool,
    },
}

impl Via {
    pub(crate) const fn record(self) -> Uuid {
        match self {
            Self::Endpoint(id) | Self::Directory { record: id, .. } => id,
        }
    }
}

/// The choices kept with a company merge record, in the CRM's and the Directory's.
fn company_choices(
    wanted: &BTreeMap<String, MergeSide>,
    input: &MergeCompany,
    applied: &BTreeMap<String, MergeSide>,
    merged_deals: &[(DealRow, DealRow)],
) -> Value {
    json!({
        "fields": wanted,
        "deal_survivors": input.deal_survivors,
        "applied": applied,
        // The deal each conflicting pipeline kept and the one it merged away, for the
        // review of the proposal after the fact.
        "deals": merged_deals
            .iter()
            .map(|(from, into)| json!({
                "pipeline": into.pipeline_slug,
                "kept": into.id,
                "merged": from.id,
            }))
            .collect::<Vec<_>>(),
    })
}

/// One tracked field whose two values differ.
#[derive(Debug, Clone)]
pub(crate) struct FieldPlan {
    pub(crate) key: String,
    pub(crate) label: String,
    pub(crate) loser: Value,
    pub(crate) survivor: Value,
    pub(crate) default: MergeSide,
}

pub(crate) fn is_empty_value(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::String(s) => s.trim().is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
        _ => false,
    }
}

fn company_value(row: &CompanyRow, key: &str) -> Value {
    match key {
        "name" => json!(row.name),
        "website" => json!(row.website),
        "owner_id" => json!(row.owner_id),
        "source" => json!(row.source),
        "relationship" => json!(row.relationship),
        other => other
            .strip_prefix("custom.")
            .and_then(|k| row.custom.get(k))
            .cloned()
            .unwrap_or(Value::Null),
    }
}

/// The merge fields of two companies: the core ones and the union of their custom keys.
fn field_keys(a: &CompanyRow, b: &CompanyRow) -> Vec<String> {
    let mut keys: Vec<String> = CORE_FIELDS.iter().map(|k| (*k).to_owned()).collect();
    let custom: BTreeSet<&String> = a
        .custom
        .as_object()
        .into_iter()
        .chain(b.custom.as_object())
        .flat_map(Map::keys)
        .collect();
    keys.extend(custom.into_iter().map(|k| format!("custom.{k}")));
    keys
}

fn label_of(key: &str, defs: &[CustomFieldDefinition]) -> String {
    match key {
        "name" => "Name".into(),
        "website" => "Website".into(),
        "owner_id" => "Owner".into(),
        "source" => "Source".into(),
        "relationship" => "Relationship".into(),
        other => {
            let bare = other.strip_prefix("custom.").unwrap_or(other);
            defs.iter()
                .find(|d| d.key == bare)
                .map_or_else(|| bare.to_owned(), |d| d.label.clone())
        }
    }
}

fn plan_fields(
    loser: &CompanyRow,
    survivor: &CompanyRow,
    defs: &[CustomFieldDefinition],
) -> Vec<FieldPlan> {
    field_keys(loser, survivor)
        .into_iter()
        .filter_map(|key| {
            let (l, s) = (company_value(loser, &key), company_value(survivor, &key));
            if l == s {
                return None;
            }
            // The survivor's value when non-empty, else the loser's (ADR-0082 step 2).
            let default = if is_empty_value(&s) && !is_empty_value(&l) {
                MergeSide::Loser
            } else {
                MergeSide::Survivor
            };
            Some(FieldPlan {
                label: label_of(&key, defs),
                key,
                loser: l,
                survivor: s,
                default,
            })
        })
        .collect()
}

/// Writes the loser's value of `key` into `row`.
fn set_value(row: &mut CompanyRow, key: &str, value: &Value) {
    match key {
        "name" => {
            if let Some(n) = value.as_str() {
                n.clone_into(&mut row.name);
            }
        }
        "website" => row.website = value.as_str().map(str::to_owned),
        "owner_id" => {
            row.owner_id = value.as_str().and_then(|s| Uuid::parse_str(s).ok());
        }
        "source" => row.source = value.as_str().map(str::to_owned),
        "relationship" => row.relationship = value.as_str().map(str::to_owned),
        other => {
            if let Some(k) = other.strip_prefix("custom.") {
                let mut map = row.custom.as_object().cloned().unwrap_or_default();
                if value.is_null() {
                    map.remove(k);
                } else {
                    map.insert(k.to_owned(), value.clone());
                }
                row.custom = Value::Object(map);
            }
        }
    }
}

pub(crate) fn json_pointer(key: &str) -> String {
    format!("/fields/{}", key.replace('~', "~0").replace('/', "~1"))
}

pub(crate) fn same_set(a: &[Uuid], b: &[Uuid]) -> bool {
    a.iter().collect::<BTreeSet<_>>() == b.iter().collect::<BTreeSet<_>>()
}

/// The snapshot half of one company: its row, domains, affiliations, field sources and deals.
async fn company_snapshot(tx: &mut Tx, id: Uuid) -> Result<Value, Failure> {
    let snapshot: Option<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object( \
           'company', to_jsonb(c), \
           'domains', COALESCE((SELECT jsonb_agg(to_jsonb(d) ORDER BY d.domain) \
               FROM crm.company_domain d WHERE d.company_id = c.id), '[]'::jsonb), \
           'affiliations', COALESCE((SELECT jsonb_agg(to_jsonb(a) ORDER BY a.person_id) \
               FROM crm.affiliation a WHERE a.company_id = c.id), '[]'::jsonb), \
           'field_sources', COALESCE((SELECT jsonb_agg(to_jsonb(f) ORDER BY f.field_key) \
               FROM crm.field_source f WHERE f.entity_id = c.id), '[]'::jsonb), \
           'deals', COALESCE((SELECT jsonb_agg(to_jsonb(x) ORDER BY x.number) \
               FROM crm.deal x WHERE x.company_id = c.id), '[]'::jsonb)) \
         FROM crm.company c WHERE c.id = $1",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    snapshot.ok_or_else(|| Failure::Error(CrmError::NotFound))
}

/// Copies the loser's `field_source` row of `key` to the survivor. With `replace` the
/// survivor's own row goes first (the loser's value was chosen: provenance follows the value);
/// without it a survivor row that exists stays.
pub(crate) async fn copy_field_source(
    tx: &mut Tx,
    loser: Uuid,
    survivor: Uuid,
    key: &str,
    replace: bool,
) -> Result<(), Failure> {
    if replace {
        sqlx::query("DELETE FROM crm.field_source WHERE entity_id = $1 AND field_key = $2")
            .bind(survivor)
            .bind(key)
            .execute(&mut **tx)
            .await?;
    }
    sqlx::query(
        "INSERT INTO crm.field_source (entity_id, field_key, source_kind, source_ref, confidence, \
         evidence, observed_at, applied_at, applied_by, proposal_ref) \
         SELECT $2, field_key, source_kind, source_ref, confidence, evidence, observed_at, \
                applied_at, applied_by, proposal_ref \
         FROM crm.field_source WHERE entity_id = $1 AND field_key = $3 \
         ON CONFLICT (entity_id, field_key) DO NOTHING",
    )
    .bind(loser)
    .bind(survivor)
    .bind(key)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Inserts the merge record under `id` (D8): the Directory's merge record id, so both records
/// share one id.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn insert_record(
    tx: &mut Tx,
    cx: &Ctx,
    id: Uuid,
    entity: &str,
    from: Uuid,
    into: Uuid,
    snapshot: &Value,
    moved: &Value,
    choices: &Value,
) -> Result<(), Failure> {
    sqlx::query(
        "INSERT INTO crm.merge_record (id, entity, from_id, into_id, snapshot, moved, choices, \
         actor, at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)",
    )
    .bind(id)
    .bind(entity)
    .bind(from)
    .bind(into)
    .bind(snapshot)
    .bind(moved)
    .bind(choices)
    .bind(cx.actor().user_id().as_uuid())
    .bind(cx.now())
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Rewrites the text keys that name the loser (`match_override.target_ref`,
/// `match_decision.result_ref`) to the survivor's key (D5).
pub(crate) async fn rewrite_match_keys(
    tx: &mut Tx,
    dir: &dyn wrapt_directory_api::DirectoryWrites,
    old: &str,
    new: &str,
    moved: &mut Moved,
) -> Result<(), Failure> {
    let overrides: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE crm.match_override SET target_ref = $2 WHERE target_ref = $1 RETURNING id",
    )
    .bind(old)
    .bind(new)
    .fetch_all(&mut **tx)
    .await?;
    crate::directory::rules::mirror_overrides(tx, dir, &overrides).await?;
    moved.add("match_override", overrides);
    let decisions: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE crm.match_decision SET result_ref = $2 WHERE result_ref = $1 RETURNING id",
    )
    .bind(old)
    .bind(new)
    .fetch_all(&mut **tx)
    .await?;
    moved.add("match_decision", decisions);
    Ok(())
}

impl Service {
    // ---------------------------------------------------------------------------- the plan

    /// Reads and locks the two companies in id order (D3) and finds the refusal, if any.
    /// A company the caller cannot read is `NotFound`.
    pub(crate) async fn plan_company(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        into: &str,
        lock: bool,
    ) -> Result<Planned, Failure> {
        let p = cx.principal();
        let loser_which = repo::parse_key(COMPANY, key).ok_or(CrmError::NotFound)?;
        let into_which = repo::parse_key(COMPANY, into)
            .ok_or_else(|| invalid("/into", "The survivor must be a company key such as C-7."))?;
        let a = company_id(tx, loser_which).await?;
        let b = company_id(tx, into_which).await?;
        if a == b {
            let row = repo::read_company_any(tx, p, Which::Id(a), true, lock).await?;
            self.require_write(cx, &row.guard()).await?;
            return Ok(Planned {
                loser: row.clone(),
                survivor: row,
                blocked: Some(Blocked {
                    code: "self",
                    message: "A company cannot be merged into itself.",
                    merged: None,
                }),
            });
        }
        let (first, second) = if a < b { (a, b) } else { (b, a) };
        if lock {
            // D3: the first lock on either row is the strongest one, in id order, so two merges
            // never upgrade a weaker lock into a cycle.
            sqlx::query("SELECT id FROM crm.company WHERE id = ANY($1) ORDER BY id FOR UPDATE")
                .bind([first, second].as_slice())
                .fetch_all(&mut **tx)
                .await?;
        }
        let r1 = repo::read_company_any(tx, p, Which::Id(first), true, lock).await?;
        let r2 = repo::read_company_any(tx, p, Which::Id(second), true, lock).await?;
        let (loser, survivor) = if r1.id == a { (r1, r2) } else { (r2, r1) };
        self.require_write(cx, &loser.guard()).await?;
        self.require_write(cx, &survivor.guard()).await?;
        // Records of two projects never merge (ADR-0112, PJ6 M4): refused before any row moves.
        if repo::project_of(loser.project_id) != repo::project_of(survivor.project_id) {
            return Err(super::cross_project().into());
        }
        let blocked = if loser.status == "merged" {
            Some(Blocked {
                code: "already_merged",
                message: "This company was already merged into another.",
                merged: Some(loser.id),
            })
        } else if survivor.status == "merged" {
            Some(Blocked {
                code: "already_merged",
                message: "The survivor was already merged into another company.",
                merged: Some(survivor.id),
            })
        } else if loser.deleted_at.is_some() || survivor.deleted_at.is_some() {
            Some(Blocked {
                code: "deleted",
                message: "A deleted company cannot be merged.",
                merged: None,
            })
        } else if loser.visibility != survivor.visibility
            || !same_set(&loser.acl_principals, &survivor.acl_principals)
            || loser.data_class != survivor.data_class
        {
            Some(Blocked {
                code: "acl_mismatch",
                message: "The two companies are visible to different people; change the visibility first.",
                merged: None,
            })
        } else {
            None
        };
        Ok(Planned {
            loser,
            survivor,
            blocked,
        })
    }

    /// The error a refusal becomes.
    pub(crate) async fn refusal(&self, tx: &mut Tx, kind: &str, blocked: &Blocked) -> Failure {
        match blocked.code {
            "self" => Failure::Error(invalid("/into", blocked.message)),
            "already_merged" => match blocked.merged {
                Some(id) => repo::already_merged(tx, kind, id).await,
                None => Failure::Error(CrmError::NotFound),
            },
            "deleted" => Failure::Error(CrmError::MergeRefused { code: "deleted" }),
            "erased" => Failure::Error(CrmError::MergeRefused { code: "erased" }),
            _ => Failure::Error(CrmError::MergeRefused {
                code: "acl_mismatch",
            }),
        }
    }

    // --------------------------------------------------------------------------- preview

    /// The deal each conflicting pipeline keeps and the one it merges away, for the review of a
    /// merge proposal: the effective choice (the request's, else the survivor's deal) while the
    /// merge is pending, the recorded one once it is applied.
    pub(crate) async fn merge_deal_choices(
        &self,
        cx: &Ctx,
        key: &str,
        into: &str,
        chosen: Option<&[DealSurvivor]>,
        applied: bool,
    ) -> Result<Vec<DealChoice>, Failure> {
        let mut tx = self.begin(cx).await?;
        let out = if applied {
            self.recorded_deal_choices(&mut tx, cx, key, into).await
        } else {
            let plan = self.plan_company(&mut tx, cx, key, into, false).await?;
            let deals = open_deals(&mut tx, &[plan.loser.id, plan.survivor.id], false).await?;
            let list = conflicts(&deals, plan.loser.id, plan.survivor.id);
            let input = MergeCompany {
                into: into.to_owned(),
                fields: None,
                deal_survivors: chosen.map(<[DealSurvivor]>::to_vec),
            };
            deal_picks(&input, &list)
                .map_err(Failure::from)
                .and_then(|picks| {
                    picks
                        .iter()
                        .map(|(kept, merged)| choice_of(kept, merged))
                        .collect()
                })
        };
        tx.rollback().await?;
        out
    }

    async fn recorded_deal_choices(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        into: &str,
    ) -> Result<Vec<DealChoice>, Failure> {
        let p = cx.principal();
        let from = repo::parse_key(COMPANY, key).ok_or(CrmError::NotFound)?;
        let to = repo::parse_key(COMPANY, into).ok_or(CrmError::NotFound)?;
        let (from, to) = (company_id(tx, from).await?, company_id(tx, to).await?);
        repo::read_company_any(tx, p, Which::Id(to), true, false).await?;
        let choices: Option<Value> = sqlx::query_scalar(
            "SELECT choices FROM crm.merge_record WHERE entity = 'company' AND from_id = $1 \
             AND into_id = $2 ORDER BY at DESC, id DESC LIMIT 1",
        )
        .bind(from)
        .bind(to)
        .fetch_optional(&mut **tx)
        .await?;
        let pairs: Vec<(Uuid, Uuid)> = choices
            .as_ref()
            .and_then(|c| c["deals"].as_array())
            .into_iter()
            .flatten()
            .filter_map(|d| {
                let id = |k: &str| d[k].as_str().and_then(|v| v.parse::<Uuid>().ok());
                Some((id("kept")?, id("merged")?))
            })
            .collect();
        let ids: Vec<Uuid> = pairs.iter().flat_map(|(a, b)| [*a, *b]).collect();
        let sql = format!("{} WHERE d.id = ANY($1)", repo::DEAL_SELECT);
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(&ids)
            .fetch_all(&mut **tx)
            .await?;
        let deals: Vec<DealRow> = rows.iter().map(repo::deal_of).collect::<Result<_, _>>()?;
        let find = |id: Uuid| deals.iter().find(|d| d.id == id);
        let mut out = Vec::new();
        for (kept, merged) in pairs {
            if let (Some(kept), Some(merged)) = (find(kept), find(merged)) {
                out.push(choice_of(kept, merged)?);
            }
        }
        out.sort_by(|a, b| a.pipeline.cmp(&b.pipeline));
        Ok(out)
    }

    pub(crate) async fn merge_preview_company_in(
        &self,
        cx: &Ctx,
        key: &str,
        into: &str,
    ) -> Result<MergePreview, Failure> {
        self.merge_admin(cx)?;
        let mut tx = self.begin(cx).await?;
        let plan = self.plan_company(&mut tx, cx, key, into, false).await?;
        let defs = custom::definitions(
            &mut tx,
            FieldEntity::Company,
            repo::project_of(plan.loser.project_id),
        )
        .await?;
        let fields = plan_fields(&plan.loser, &plan.survivor, &defs)
            .into_iter()
            .map(|f| MergeFieldDiff {
                key: f.key,
                label: f.label,
                loser_value: f.loser,
                survivor_value: f.survivor,
                default: f.default,
            })
            .collect();
        let deals = open_deals(&mut tx, &[plan.loser.id, plan.survivor.id], false).await?;
        let mut deal_conflicts = Vec::new();
        for (pipeline, l, s) in conflicts(&deals, plan.loser.id, plan.survivor.id) {
            deal_conflicts.push(DealConflict {
                pipeline,
                loser_deal: view::deal_summary(&l)?,
                survivor_deal: view::deal_summary(&s)?,
            });
        }
        let moves = MergeMoves {
            domains: count_rows(
                &mut tx,
                "SELECT count(*) FROM crm.company_domain WHERE company_id = $1",
                plan.loser.id,
            )
            .await?,
            contacts: count_rows(
                &mut tx,
                "SELECT count(*) FROM crm.affiliation WHERE company_id = $1",
                plan.loser.id,
            )
            .await?,
            deals: count_rows(
                &mut tx,
                "SELECT count(*) FROM crm.deal WHERE company_id = $1 AND status <> 'merged'",
                plan.loser.id,
            )
            .await?
            .saturating_sub(u32::try_from(deal_conflicts.len()).unwrap_or(0)),
            accounts: count_rows(
                &mut tx,
                "SELECT count(*) FROM crm.company_account WHERE company_id = $1",
                plan.loser.id,
            )
            .await?,
            timeline_items: count_rows(
                &mut tx,
                "SELECT count(*) FROM crm.timeline_item WHERE company_id = $1",
                plan.loser.id,
            )
            .await?,
            ..MergeMoves::default()
        };
        let blocked = plan.blocked.as_ref().map(|b| MergeBlocked {
            code: b.code.to_owned(),
            message: b.message.to_owned(),
        });
        tx.rollback().await?;
        Ok(MergePreview {
            from: entity_ref(&plan.loser),
            into: entity_ref(&plan.survivor),
            fields,
            deal_conflicts,
            moves,
            blocked,
        })
    }

    /// The pair check of a `crm.merge` proposal (D11): both rows exist and are readable and
    /// writable by the caller, neither is merged or deleted and their visibility is equal.
    /// Returns the loser's version and status; nothing is locked or written.
    pub(crate) async fn check_company_pair(
        &self,
        cx: &Ctx,
        key: &str,
        into: &str,
    ) -> Result<(Version, String), Failure> {
        let mut tx = self.begin(cx).await?;
        let plan = self.plan_company(&mut tx, cx, key, into, false).await?;
        if let Some(blocked) = &plan.blocked {
            let failure = self.refusal(&mut tx, "company", blocked).await;
            tx.rollback().await?;
            return Err(failure);
        }
        tx.rollback().await?;
        Ok((plan.loser.version, plan.loser.status))
    }

    /// Admin only; an agent never applies a merge (PRD-10 section 9).
    pub(crate) fn merge_admin(&self, cx: &Ctx) -> Result<(), CrmError> {
        self.module_access(cx, Action::Admin)?;
        if is_agent(cx) {
            // Agents propose (`Service::propose_merge`, called by the REST handler and the
            // `crm.propose_merge` tool); they never merge.
            return Err(CrmError::Forbidden);
        }
        require_admin(cx.principal()).map_err(|_| CrmError::Forbidden)
    }

    // ----------------------------------------------------------------------------- merge

    pub(crate) async fn merge_company_in(
        &self,
        cx: &Ctx,
        key: &str,
        input: MergeCompany,
        expected: Option<Version>,
    ) -> Result<Company, Failure> {
        self.merge_admin(cx)?;
        let (s, caller, key) = (self.clone(), cx.clone(), key.to_owned());
        let outcome = in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, key, input) = (s.clone(), caller.clone(), key.clone(), input.clone());
            Box::pin(async move { s.merge_company_tx(tx, &cx, &key, &input, expected).await })
        })
        .await;
        retryable(outcome)
    }

    pub(crate) async fn merge_company_tx(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        input: &MergeCompany,
        expected: Option<Version>,
    ) -> Result<Company, Failure> {
        // A merge queues behind a running merge, writer or restore of the same company, and
        // moves many rows: it gets the worker's statement timeout, not the request's 5 s.
        sqlx::query("SET LOCAL statement_timeout = '60s'")
            .execute(&mut **tx)
            .await?;
        lock_merge_shared(tx).await?;
        let plan = self.plan_company(tx, cx, key, &input.into, true).await?;
        if let Some(blocked) = &plan.blocked {
            return Err(self.refusal(tx, "company", blocked).await);
        }
        let (loser, survivor) = (plan.loser, plan.survivor);
        if expected.is_some() {
            let current = view::company(tx, &self.currencies(), cx.principal(), &loser).await?;
            Service::stale(expected, loser.version, loser.id, &current)?;
        }
        let survivor = self
            .merge_company_body(
                tx,
                cx,
                loser,
                survivor,
                input,
                Via::Endpoint(Uuid::now_v7()),
            )
            .await?;
        view::company(tx, &self.currencies(), cx.principal(), &survivor).await
    }

    /// Everything of a company merge after its checks: the field choices, the deal survivors, the
    /// moves, the tombstone, the merge record and the v1 event. `via` says who started it: the
    /// CRM's endpoint, which runs the merge in the Directory at the graph step, or the Directory
    /// (the merge already happened there; the record id is the Directory's). Returns the
    /// survivor as saved.
    #[allow(clippy::too_many_lines)]
    pub(crate) async fn merge_company_body(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        loser: CompanyRow,
        mut survivor: CompanyRow,
        input: &MergeCompany,
        via: Via,
    ) -> Result<CompanyRow, Failure> {
        let record = via.record();
        if matches!(via, Via::Endpoint(_)) {
            // The Directory must hold both rows before it merges them.
            mirror::mirror_company_row(tx, self.dir(), loser.id).await?;
            mirror::mirror_company_row(tx, self.dir(), survivor.id).await?;
        }
        let now = cx.now();
        let actor_id = cx.actor().user_id().as_uuid();
        let actor = serde_json::to_value(cx.actor()).map_err(unavailable)?;
        let (loser_key, survivor_key) = (loser.key(), survivor.key());

        // Field choices and deal survivors are checked before any row changes.
        let defs =
            custom::definitions(tx, FieldEntity::Company, repo::project_of(loser.project_id))
                .await?;
        let wanted = input.fields.clone().unwrap_or_default();
        let known = field_keys(&loser, &survivor);
        for k in wanted.keys() {
            if !known.contains(k) {
                return Err(
                    invalid(&json_pointer(k), "This field cannot be chosen in a merge.").into(),
                );
            }
        }
        let fields = plan_fields(&loser, &survivor, &defs);

        // D3: both companies' aggregates (id order), then the open deals of both (id order).
        for id in sorted(loser.id, survivor.id) {
            self.lock_aggregates(tx, id).await?;
        }
        let deals = open_deals(tx, &[loser.id, survivor.id], true).await?;
        let conflict_list = conflicts(&deals, loser.id, survivor.id);
        let picks = deal_picks(input, &conflict_list)?;

        // D8: the snapshot is taken before anything changes.
        let snapshot = json!({
            "from": company_snapshot(tx, loser.id).await?,
            "into": company_snapshot(tx, survivor.id).await?,
        });
        let mut moved = Moved::default();
        // What undoing the merge needs: the rows of both companies before any change.
        let recorder = Recorder::start(tx, Kind::Company, loser.id, survivor.id).await?;
        let mut deal_graph: Vec<Value> = Vec::new();

        // D4: fields and provenance.
        let before = survivor.clone();
        let mut applied: BTreeMap<String, MergeSide> = BTreeMap::new();
        let mut changes: BTreeMap<String, FieldChange> = BTreeMap::new();
        for f in &fields {
            let side = wanted.get(&f.key).copied().unwrap_or(f.default);
            applied.insert(f.key.clone(), side);
            if side == MergeSide::Loser {
                set_value(&mut survivor, &f.key, &f.loser);
            }
        }
        for k in &known {
            let side = applied.get(k).copied();
            copy_field_source(tx, loser.id, survivor.id, k, side == Some(MergeSide::Loser)).await?;
        }
        for k in applied
            .iter()
            .filter(|(_, side)| **side == MergeSide::Loser)
            .map(|(k, _)| k)
        {
            diff(
                &mut changes,
                k,
                &company_value(&before, k),
                &company_value(&survivor, k),
            )?;
        }
        sqlx::query("DELETE FROM crm.field_source WHERE entity_id = $1")
            .bind(loser.id)
            .execute(&mut **tx)
            .await?;

        // D6: the other deal of every conflicting pipeline becomes `merged`.
        let mut merged_deals: Vec<(DealRow, DealRow)> = Vec::new();
        for (winner, other) in picks {
            let trail = self.merge_deal(tx, cx, &other, &winner).await?;
            deal_graph.push(json!({"loser": other.id, "winner": winner.id, "trail": trail}));
            merged_deals.push((other, winner));
        }

        // D5: the moves.
        let loser_text = loser.id.to_string();
        let survivor_text = survivor.id.to_string();
        let moved_deals = self
            .move_deals(tx, cx, &loser, &survivor, &mut moved)
            .await?;
        let domains: Vec<String> = {
            if repo_has_primary_domain(tx, survivor.id).await? {
                sqlx::query(
                    "UPDATE crm.company_domain SET is_primary = false \
                     WHERE company_id = $1 AND is_primary",
                )
                .bind(loser.id)
                .execute(&mut **tx)
                .await?;
            }
            sqlx::query_scalar(
                "UPDATE crm.company_domain SET company_id = $2 WHERE company_id = $1 \
                 RETURNING domain",
            )
            .bind(loser.id)
            .bind(survivor.id)
            .fetch_all(&mut **tx)
            .await?
        };
        moved.add("company_domain", domains);
        let affected = move_affiliations(tx, loser.id, survivor.id, &mut moved).await?;
        let accounts: Vec<(String, String)> = sqlx::query_as(
            "UPDATE crm.company_account SET company_id = $2, updated_at = $3 \
             WHERE company_id = $1 RETURNING namespace, account_id",
        )
        .bind(loser.id)
        .bind(survivor.id)
        .bind(now)
        .fetch_all(&mut **tx)
        .await?;
        moved.add(
            "company_account",
            accounts.iter().map(|(n, a)| format!("{n}:{a}")),
        );
        move_timeline(
            tx,
            &loser,
            &survivor,
            &loser_text,
            &survivor_text,
            &mut moved,
        )
        .await?;
        let fires: Vec<String> = sqlx::query_scalar(
            "INSERT INTO crm.signal_fire (rule_key, company_id, last_fired_at) \
             SELECT rule_key, $2, last_fired_at FROM crm.signal_fire WHERE company_id = $1 \
             ON CONFLICT (rule_key, company_id) DO UPDATE SET \
               last_fired_at = GREATEST(crm.signal_fire.last_fired_at, EXCLUDED.last_fired_at) \
             RETURNING rule_key",
        )
        .bind(loser.id)
        .bind(survivor.id)
        .fetch_all(&mut **tx)
        .await?;
        sqlx::query("DELETE FROM crm.signal_fire WHERE company_id = $1")
            .bind(loser.id)
            .execute(&mut **tx)
            .await?;
        moved.add("signal_fire", fires);
        let tasks: Vec<Uuid> = sqlx::query_scalar(
            "UPDATE crm.linked_task SET company_id = $2 WHERE company_id = $1 RETURNING task_id",
        )
        .bind(loser.id)
        .bind(survivor.id)
        .fetch_all(&mut **tx)
        .await?;
        moved.add("linked_task", tasks);
        let suggestions: Vec<String> = sqlx::query_scalar(
            "UPDATE crm.company_suggestion SET company_id = $2 WHERE company_id = $1 \
             RETURNING domain",
        )
        .bind(loser.id)
        .bind(survivor.id)
        .fetch_all(&mut **tx)
        .await?;
        moved.add("company_suggestion", suggestions);
        let customers: Vec<String> = sqlx::query_scalar(
            "UPDATE crm.revenue_customer SET company_id = $2 WHERE company_id = $1 \
             RETURNING source_id || ':' || customer_ref",
        )
        .bind(loser.id)
        .bind(survivor.id)
        .fetch_all(&mut **tx)
        .await?;
        moved.add("revenue_customer", customers);
        rewrite_match_keys(tx, self.dir(), &loser_key, &survivor_key, &mut moved).await?;
        sqlx::query("DELETE FROM crm.company_summary WHERE company_id = $1")
            .bind(loser.id)
            .execute(&mut **tx)
            .await?;
        let earlier: Vec<Uuid> = sqlx::query_scalar(
            "UPDATE crm.company SET merged_into_id = $2, updated_at = $3 \
             WHERE merged_into_id = $1 RETURNING id",
        )
        .bind(loser.id)
        .bind(survivor.id)
        .bind(now)
        .fetch_all(&mut **tx)
        .await?;
        moved.add("company_merged_into", earlier.clone());

        // The loser becomes a tombstone; the survivor takes the chosen fields.
        let loser_version = next_version(loser.version)?;
        sqlx::query(
            "UPDATE crm.company SET status = 'merged', merged_into_id = $2, version = $3, \
             updated_at = $4, updated_by = $5, updated_via = $6 WHERE id = $1",
        )
        .bind(loser.id)
        .bind(survivor.id)
        .bind(loser_version)
        .bind(now)
        .bind(actor_id)
        .bind(&actor)
        .execute(&mut **tx)
        .await?;
        survivor.version = next_version(survivor.version)?;
        survivor.updated_at = now;
        survivor.updated_by = actor_id;
        survivor.updated_via = actor.clone();
        repo::save_company(tx, &survivor).await?;
        let renamed = survivor.name != before.name;
        self.mirror_titles(tx, cx, &survivor, renamed).await?;

        // The graph: the surviving deal's `deal_of` link and the company's links (ADR-0008).
        if matches!(via, Via::Endpoint(_)) {
            let choices = company_choices(&wanted, input, &applied, &merged_deals);
            mirror::directory_merge(
                tx,
                self.dir(),
                EntityKind::Organization,
                loser.id,
                survivor.id,
                record,
                choices,
            )
            .await?;
        }
        for (_, id) in &moved_deals {
            self.deps
                .graph
                .set_fk_link(tx, *id, Some(survivor.id), "deal_of", "company_id")
                .await?;
        }
        for (person, current) in &affected {
            self.sync_works_at(tx, *person, survivor.id, *current)
                .await?;
        }

        // Derived rows of the survivor.
        for (namespace, account_id) in &accounts {
            let account = AccountRef {
                namespace: namespace.clone(),
                account_id: account_id.clone(),
            };
            // The survivor's summary is refreshed once, below.
            self.rebuild_after_link_with(
                tx,
                &account,
                &[survivor.id],
                &mut Refresh::Later(&mut BTreeSet::new()),
            )
            .await?;
        }
        self.refresh_summary(tx, survivor.id).await?;
        // The moved deals take the survivor's final fields, whether or not any field changed.
        let moved_ids: Vec<Uuid> = moved_deals.iter().map(|(_, id)| *id).collect();
        self.refresh_deals_forced(tx, cx, &survivor, &changes, &moved_ids)
            .await?;
        for (_, winner) in &merged_deals {
            self.recompute_mirror(tx, cx, winner.id).await?;
        }

        // D8 and D7.
        let choices = company_choices(&wanted, input, &applied, &merged_deals);
        recorder.finish(tx, &mut moved, deal_graph).await?;
        insert_record(
            tx,
            cx,
            record,
            "company",
            loser.id,
            survivor.id,
            &snapshot,
            &moved.into_value(),
            &choices,
        )
        .await?;
        let people: Vec<Uuid> = affected.iter().map(|(person, _)| *person).collect();
        mirror::mirror_company_after_merge(
            tx,
            self.dir(),
            loser.id,
            survivor.id,
            &earlier,
            &people,
        )
        .await?;
        let payload = CompanyMergedV1 {
            from: MergedCompanyRef {
                id: loser.id,
                reference: loser_key,
                name: loser.name.clone(),
            },
            into: MergedCompanyRef {
                id: survivor.id,
                reference: survivor_key,
                name: survivor.name.clone(),
            },
            moved_deals: moved_deals
                .iter()
                .map(|(key, id)| DealRef {
                    id: *id,
                    reference: key.clone(),
                })
                .collect(),
            merged_deals: merged_deals
                .iter()
                .map(|(from, into)| MergedDeal {
                    from: DealRef {
                        id: from.id,
                        reference: from.key(),
                    },
                    into: DealRef {
                        id: into.id,
                        reference: into.key(),
                    },
                })
                .collect(),
            merge_record: record,
        };
        self.emit(
            tx,
            "crm.company.merged",
            &survivor.key(),
            survivor.id,
            survivor.version,
            &payload,
            acl_snapshot(&survivor.guard())?,
            companies::facets(&survivor),
        )
        .await?;
        Ok(survivor)
    }

    /// Marks `other` merged into `winner` and moves what hangs on it (D6): timeline items,
    /// linked tasks, earlier merges; then the graph merge so `D-41` resolves to `D-40`.
    async fn merge_deal(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        other: &DealRow,
        winner: &DealRow,
    ) -> Result<wrapt_graph::MergeTrail, Failure> {
        let version = next_version(other.version)?;
        sqlx::query(
            "UPDATE crm.deal SET status = 'merged', merged_into_id = $2, version = $3, \
             updated_at = $4, updated_by = $5, updated_via = $6, next_action_task_id = NULL, \
             next_action_kind = NULL, next_action_due = NULL, next_action_key = NULL, \
             next_action_suggested = false, no_next_action_since = NULL, \
             no_next_action_notified_at = NULL \
             WHERE id = $1",
        )
        .bind(other.id)
        .bind(winner.id)
        .bind(version)
        .bind(cx.now())
        .bind(cx.actor().user_id().as_uuid())
        .bind(serde_json::to_value(cx.actor()).map_err(unavailable)?)
        .execute(&mut **tx)
        .await?;
        sqlx::query(
            "UPDATE crm.timeline_item SET deal_id = $2, \
               visibility_entity_id = CASE WHEN visibility_entity_id = $1 THEN $2 \
                                           ELSE visibility_entity_id END, \
               visibility_ref = CASE WHEN visibility_entity_id = $1 THEN $4 ELSE visibility_ref END, \
               subject_ref = CASE WHEN subject_ref = $3 THEN $4 ELSE subject_ref END, \
               payload = CASE WHEN payload->>'deal' = $3 \
                              THEN payload || jsonb_build_object('deal', $4::text) ELSE payload END \
             WHERE deal_id = $1",
        )
        .bind(other.id)
        .bind(winner.id)
        .bind(other.key())
        .bind(winner.key())
        .execute(&mut **tx)
        .await?;
        sqlx::query("UPDATE crm.linked_task SET deal_id = $2 WHERE deal_id = $1")
            .bind(other.id)
            .bind(winner.id)
            .execute(&mut **tx)
            .await?;
        sqlx::query("UPDATE crm.deal SET merged_into_id = $2 WHERE merged_into_id = $1")
            .bind(other.id)
            .bind(winner.id)
            .execute(&mut **tx)
            .await?;
        // The trail goes into the merge record: the undo restores the deal in the graph with it.
        Ok(self
            .deps
            .graph
            .merge_recorded(tx, other.id, winner.id)
            .await?
            .trail)
    }

    /// Moves every deal of the loser to the survivor (closed ones unchanged); returns the
    /// `(key, id)` of the ones that are not `merged`.
    async fn move_deals(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        loser: &CompanyRow,
        survivor: &CompanyRow,
        moved: &mut Moved,
    ) -> Result<Vec<(String, Uuid)>, Failure> {
        let rows = sqlx::query(
            "UPDATE crm.deal SET company_id = $2, version = version + 1, updated_at = $3, \
             updated_by = $4, updated_via = $5 WHERE company_id = $1 \
             RETURNING id, number, status",
        )
        .bind(loser.id)
        .bind(survivor.id)
        .bind(cx.now())
        .bind(cx.actor().user_id().as_uuid())
        .bind(serde_json::to_value(cx.actor()).map_err(unavailable)?)
        .fetch_all(&mut **tx)
        .await?;
        let mut live = Vec::new();
        let mut all = Vec::new();
        for row in &rows {
            let id: Uuid = row.try_get("id")?;
            let number: i64 = row.try_get("number")?;
            all.push(id);
            if row.try_get::<String, _>("status")? != "merged" {
                live.push((format!("{DEAL}-{number}"), id));
            }
        }
        live.sort();
        moved.add("deal", all);
        Ok(live)
    }
}

// ------------------------------------------------------------------------------ the moves

/// Moves the loser's affiliations (D5) and returns each affected person with
/// whether the affiliation they now hold at the survivor is current.
async fn move_affiliations(
    tx: &mut Tx,
    loser: Uuid,
    survivor: Uuid,
    moved: &mut Moved,
) -> Result<Vec<(Uuid, bool)>, Failure> {
    let survivor_primary: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM crm.affiliation WHERE company_id = $1 AND is_primary_contact)",
    )
    .bind(survivor)
    .fetch_one(&mut **tx)
    .await?;
    if survivor_primary {
        // Two different primary contacts would collide on `one_primary_contact`: the loser's
        // is demoted, the survivor's stays.
        let demoted: Vec<Uuid> = sqlx::query_scalar(
            "UPDATE crm.affiliation SET is_primary_contact = false \
             WHERE company_id = $1 AND is_primary_contact RETURNING person_id",
        )
        .bind(loser)
        .fetch_all(&mut **tx)
        .await?;
        moved.add("demoted_primary_contact", demoted);
    }
    // A person who already works at the survivor keeps that row: it takes the loser's title when
    // it has none, and the primary flag when the survivor has no primary contact.
    let collisions = sqlx::query(
        "DELETE FROM crm.affiliation l WHERE l.company_id = $1 AND EXISTS ( \
           SELECT 1 FROM crm.affiliation s WHERE s.company_id = $2 AND s.person_id = l.person_id) \
         RETURNING l.person_id, l.title, l.is_current, l.is_primary_contact",
    )
    .bind(loser)
    .bind(survivor)
    .fetch_all(&mut **tx)
    .await?;
    let mut affected: BTreeMap<Uuid, bool> = BTreeMap::new();
    for row in &collisions {
        let person: Uuid = row.try_get("person_id")?;
        let current: bool = sqlx::query_scalar(
            "UPDATE crm.affiliation SET title = COALESCE(title, $3), \
               is_current = is_current OR $4, \
               is_primary_contact = is_primary_contact OR ($5 AND NOT EXISTS ( \
                 SELECT 1 FROM crm.affiliation x WHERE x.company_id = $2 AND x.is_primary_contact)) \
             WHERE company_id = $2 AND person_id = $1 RETURNING is_current",
        )
        .bind(person)
        .bind(survivor)
        .bind(row.try_get::<Option<String>, _>("title")?)
        .bind(row.try_get::<bool, _>("is_current")?)
        .bind(row.try_get::<bool, _>("is_primary_contact")?)
        .fetch_one(&mut **tx)
        .await?;
        affected.insert(person, current);
    }
    moved.add("affiliation_merged", affected.keys().copied());
    let rest = sqlx::query(
        "UPDATE crm.affiliation SET company_id = $2 WHERE company_id = $1 \
         RETURNING person_id, is_current",
    )
    .bind(loser)
    .bind(survivor)
    .fetch_all(&mut **tx)
    .await?;
    let mut contacts = Vec::new();
    for row in &rest {
        let person: Uuid = row.try_get("person_id")?;
        contacts.push(person);
        affected.insert(person, row.try_get("is_current")?);
    }
    moved.add("affiliation", contacts);
    Ok(affected.into_iter().collect())
}

/// Moves the loser's timeline items (D5): the company and the entity that decides visibility
/// follow; a `dedupe_key` that embeds the loser's id is rewritten unless the survivor already
/// has that key (then both items stay, except a derived weekly product item, which the
/// rebuild writes for the survivor).
async fn move_timeline(
    tx: &mut Tx,
    loser: &CompanyRow,
    survivor: &CompanyRow,
    loser_text: &str,
    survivor_text: &str,
    moved: &mut Moved,
) -> Result<(), Failure> {
    sqlx::query(
        "DELETE FROM crm.timeline_item t WHERE t.company_id = $1 AND t.kind = 'product.week' \
           AND position($2 in t.dedupe_key) > 0 AND EXISTS ( \
             SELECT 1 FROM crm.timeline_item x \
             WHERE x.dedupe_key = replace(t.dedupe_key, $2, $3))",
    )
    .bind(loser.id)
    .bind(loser_text)
    .bind(survivor_text)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "UPDATE crm.timeline_item t SET dedupe_key = replace(t.dedupe_key, $2, $3) \
         WHERE t.company_id = $1 AND position($2 in t.dedupe_key) > 0 AND NOT EXISTS ( \
           SELECT 1 FROM crm.timeline_item x WHERE x.dedupe_key = replace(t.dedupe_key, $2, $3))",
    )
    .bind(loser.id)
    .bind(loser_text)
    .bind(survivor_text)
    .execute(&mut **tx)
    .await?;
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE crm.timeline_item SET company_id = $2, \
           visibility_entity_id = CASE WHEN visibility_entity_id = $1 THEN $2 \
                                       ELSE visibility_entity_id END, \
           visibility_ref = CASE WHEN visibility_entity_id = $1 THEN $4 ELSE visibility_ref END, \
           subject_ref = CASE WHEN subject_ref = $3 THEN $4 ELSE subject_ref END, \
           payload = CASE WHEN payload->>'company' = $3 \
                          THEN payload || jsonb_build_object('company', $4::text) ELSE payload END \
         WHERE company_id = $1 RETURNING id",
    )
    .bind(loser.id)
    .bind(survivor.id)
    .bind(loser.key())
    .bind(survivor.key())
    .fetch_all(&mut **tx)
    .await?;
    moved.add("timeline_item", ids);
    Ok(())
}

// ---------------------------------------------------------------------------- small reads

async fn company_id(tx: &mut Tx, which: Which) -> Result<Uuid, Failure> {
    let id: Option<Uuid> = match which {
        Which::Id(id) => {
            sqlx::query_scalar("SELECT id FROM crm.company WHERE id = $1")
                .bind(id)
                .fetch_optional(&mut **tx)
                .await?
        }
        Which::Number(n) => {
            sqlx::query_scalar("SELECT id FROM crm.company WHERE number = $1")
                .bind(n)
                .fetch_optional(&mut **tx)
                .await?
        }
    };
    id.ok_or_else(|| Failure::Error(CrmError::NotFound))
}

async fn repo_has_primary_domain(tx: &mut Tx, company: Uuid) -> Result<bool, Failure> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM crm.company_domain WHERE company_id = $1 AND is_primary)",
    )
    .bind(company)
    .fetch_one(&mut **tx)
    .await?)
}

pub(crate) async fn count_rows(tx: &mut Tx, sql: &'static str, id: Uuid) -> Result<u32, Failure> {
    let n: i64 = sqlx::query_scalar(sql)
        .bind(id)
        .fetch_one(&mut **tx)
        .await?;
    Ok(u32::try_from(n).unwrap_or(u32::MAX))
}

fn entity_ref(row: &CompanyRow) -> EntityRef {
    EntityRef {
        key: row.key(),
        name: row.name.clone(),
    }
}

pub(crate) fn sorted(a: Uuid, b: Uuid) -> [Uuid; 2] {
    if a < b { [a, b] } else { [b, a] }
}

/// The live open deals of the companies, in id order, locked when asked.
async fn open_deals(tx: &mut Tx, companies: &[Uuid], lock: bool) -> Result<Vec<DealRow>, Failure> {
    let sql = format!(
        "{} WHERE d.company_id = ANY($1) AND d.status = 'open' AND d.deleted_at IS NULL \
         ORDER BY d.id{}",
        repo::DEAL_SELECT,
        if lock { " FOR UPDATE OF d" } else { "" }
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(companies)
        .fetch_all(&mut **tx)
        .await?;
    rows.iter()
        .map(|r| repo::deal_of(r).map_err(Failure::from))
        .collect()
}

/// One conflicting pipeline of a company merge: the deal that survives and the one merged away.
#[derive(Debug, Clone)]
pub(crate) struct DealChoice {
    pub(crate) pipeline: String,
    pub(crate) kept: DealSummary,
    pub(crate) merged: DealSummary,
}

fn choice_of(kept: &DealRow, merged: &DealRow) -> Result<DealChoice, Failure> {
    Ok(DealChoice {
        pipeline: kept.pipeline_slug.clone(),
        kept: view::deal_summary(kept)?,
        merged: view::deal_summary(merged)?,
    })
}

/// The pipelines in which both companies have an open deal: `(slug, loser deal, survivor deal)`.
fn conflicts(deals: &[DealRow], loser: Uuid, survivor: Uuid) -> Vec<(String, DealRow, DealRow)> {
    let mut out = Vec::new();
    for l in deals.iter().filter(|d| d.company_id == loser) {
        if let Some(s) = deals
            .iter()
            .find(|d| d.company_id == survivor && d.pipeline_id == l.pipeline_id)
        {
            out.push((l.pipeline_slug.clone(), l.clone(), s.clone()));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// `(winner, other)` per conflict: the request's choice, else the survivor company's deal.
fn deal_picks(
    input: &MergeCompany,
    conflict_list: &[(String, DealRow, DealRow)],
) -> Result<Vec<(DealRow, DealRow)>, CrmError> {
    let chosen = input.deal_survivors.clone().unwrap_or_default();
    let mut seen = BTreeSet::new();
    for (i, c) in chosen.iter().enumerate() {
        let pointer = format!("/deal_survivors/{i}");
        let Some((_, l, s)) = conflict_list
            .iter()
            .find(|(slug, _, _)| *slug == c.pipeline)
        else {
            return Err(invalid(
                &format!("{pointer}/pipeline"),
                "Both companies have no open deal in this pipeline.",
            ));
        };
        if !seen.insert(c.pipeline.clone()) {
            return Err(invalid(
                &format!("{pointer}/pipeline"),
                "The pipeline is named twice.",
            ));
        }
        if c.deal != l.key() && c.deal != s.key() {
            return Err(invalid(
                &format!("{pointer}/deal"),
                "The deal must be one of the two open deals of the pipeline.",
            ));
        }
    }
    Ok(conflict_list
        .iter()
        .map(
            |(slug, l, s)| match chosen.iter().find(|c| c.pipeline == *slug) {
                Some(c) if c.deal == l.key() => (l.clone(), s.clone()),
                _ => (s.clone(), l.clone()),
            },
        )
        .collect())
}
