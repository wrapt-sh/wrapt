//! Undoing a merge the CRM applied (ADR-0126 section 8, OD4 a, DR5c part 2).
//!
//! A merge records, next to the ids it moved, what it needs to be undone (`moved.format` 2):
//! * `moved.before` and `moved.after`: for every table the merge changes rows of (the [`Spec`]s),
//!   the rows of each *group* the merge changed, as they were and as the merge left them. A group
//!   is the rows of the two records that share an identity (a domain, a person, a deal);
//!   unchanged groups are not stored. The same two maps carry the survivor's fields the merge
//!   changed (`company` or `person`: `{id, field, value}`);
//! * `moved.deal_graph`: the graph trail of every deal the merge folded into another.
//!
//! The undo reverses a group only while the rows of the two records still equal what the merge
//! left (versions and update times aside): a row edited, moved or deleted since keeps its newer
//! state, is left out of the restore and is listed in `undo_result` as kept (ids and reasons,
//! never a value). A restore that would break a unique key is kept too. Records written before
//! `format` 2 restore what their id lists allow (a foreign key moved back while it still names the
//! survivor) and list the rest as kept.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_crm_api::{
    AccountRef, CompanyUpdatedV1, DealUpdatedV1, FieldChange, PersonChangesV1, PersonUpdatedV1,
};
use wrapt_db::Tx;
use wrapt_directory_api::EntityKind;
use wrapt_graph::{GraphError, MergeTrail, Unmerge};

use super::merge::{Moved, lock_merge_shared, sorted};
use super::timeline::Refresh;
use super::{Failure, Service, acl_snapshot, companies, unavailable};
use crate::directory::unmerged::DirectoryUnmerge;
use crate::directory::{mirror, rules};
use crate::repo::{self, DealRow};

// ---------------------------------------------------------------------------------- the specs

/// How a group is written back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    /// The group's current rows are deleted and its rows from before the merge inserted (rows
    /// whose key moves with the merge, or that the merge deleted).
    Replace,
    /// The row stays and gets its columns back (a row with its own id and foreign keys).
    Patch,
}

/// A table a merge changes rows of.
#[derive(Debug)]
pub(crate) struct Spec {
    pub(crate) table: &'static str,
    /// The column that ties a row to one of the two records.
    pub(crate) scope: &'static str,
    /// The columns that identify a row across the merge; for [`Mode::Patch`] the primary key.
    pub(crate) ident: &'static [&'static str],
    pub(crate) mode: Mode,
    /// Columns left out of every comparison and never written back.
    pub(crate) ignore: &'static [&'static str],
    /// The timeline: its `payload` stays (only the keys a merge rewrites are kept).
    pub(crate) timeline: bool,
}

const ROW_STAMPS: &[&str] = &["version", "updated_at", "updated_by", "updated_via"];

const fn replace(
    table: &'static str,
    scope: &'static str,
    ident: &'static [&'static str],
    ignore: &'static [&'static str],
) -> Spec {
    Spec {
        table,
        scope,
        ident,
        mode: Mode::Replace,
        ignore,
        timeline: false,
    }
}

const fn patch(
    table: &'static str,
    scope: &'static str,
    ident: &'static [&'static str],
    ignore: &'static [&'static str],
    timeline: bool,
) -> Spec {
    Spec {
        table,
        scope,
        ident,
        mode: Mode::Patch,
        ignore,
        timeline,
    }
}

/// The tables a company merge changes.
pub(crate) const COMPANY_SPECS: &[Spec] = &[
    replace("company_domain", "company_id", &["domain"], &[]),
    replace("affiliation", "company_id", &["person_id"], &[]),
    replace(
        "company_account",
        "company_id",
        &["namespace", "account_id"],
        &["updated_at"],
    ),
    replace("signal_fire", "company_id", &["rule_key"], &[]),
    replace("company_suggestion", "company_id", &["domain"], &[]),
    replace(
        "revenue_customer",
        "company_id",
        &["source_id", "customer_ref"],
        &[],
    ),
    replace("field_source", "entity_id", &["field_key"], &[]),
    patch(
        "linked_task",
        "company_id",
        &["task_id"],
        &["updated_at"],
        false,
    ),
    patch(
        "timeline_item",
        "company_id",
        &["id"],
        &["updated_at"],
        true,
    ),
    patch("deal", "company_id", &["id"], ROW_STAMPS, false),
];

/// The tables a person merge changes.
pub(crate) const PERSON_SPECS: &[Spec] = &[
    replace("person_email", "person_id", &["email"], &[]),
    replace("affiliation", "person_id", &["company_id"], &[]),
    replace("field_source", "entity_id", &["field_key"], &[]),
    replace("person_touch", "person_id", &[], &["updated_at"]),
    patch("timeline_item", "person_id", &["id"], &["updated_at"], true),
];

/// Which of the two merges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Company,
    Person,
}

impl Kind {
    pub(crate) const fn table(self) -> &'static str {
        match self {
            Self::Company => "company",
            Self::Person => "person",
        }
    }

    const fn specs(self) -> &'static [Spec] {
        match self {
            Self::Company => COMPANY_SPECS,
            Self::Person => PERSON_SPECS,
        }
    }

    /// The columns a merge can change on the survivor (custom values are `custom.<key>`).
    const fn fields(self) -> &'static [&'static str] {
        match self {
            Self::Company => &["name", "website", "owner_id", "source", "relationship"],
            Self::Person => &[
                "full_name",
                "phone",
                "linkedin_url",
                "title",
                "last_seen_at",
                "last_meeting_at",
                "last_meeting_ref",
            ],
        }
    }

    /// The columns of the loser's row a merge changes (restored from the snapshot).
    const fn loser_columns(self) -> &'static [&'static str] {
        match self {
            Self::Company => &["status", "merged_into_id"],
            Self::Person => &[
                "status",
                "merged_into_id",
                "full_name",
                "phone",
                "linkedin_url",
                "title",
                "custom",
            ],
        }
    }
}

fn count(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

// ------------------------------------------------------------------------------- the images

/// The rows of every spec's table that belong to the two records.
pub(crate) type Images = BTreeMap<&'static str, Vec<Value>>;

/// The keys of a timeline item's payload a merge rewrites.
const PAYLOAD_KEYS: [&str; 3] = ["company", "person", "deal"];

async fn rows_of(tx: &mut Tx, spec: &Spec, ids: &[Uuid]) -> Result<Vec<Value>, Failure> {
    let select = if spec.timeline {
        "to_jsonb(t) || jsonb_build_object('_payload', jsonb_build_object( \
           'company', t.payload->'company', 'person', t.payload->'person', \
           'deal', t.payload->'deal'))"
    } else {
        "to_jsonb(t)"
    };
    let sql = format!(
        "SELECT {select} FROM crm.{} t WHERE t.{} = ANY($1)",
        spec.table, spec.scope
    );
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .bind(ids)
        .fetch_all(&mut **tx)
        .await?)
}

/// Captures the rows of both records in every table the merge changes.
pub(crate) async fn capture(
    tx: &mut Tx,
    specs: &[Spec],
    ids: [Uuid; 2],
) -> Result<Images, Failure> {
    let mut out = Images::new();
    for spec in specs {
        out.insert(spec.table, rows_of(tx, spec, &ids).await?);
    }
    Ok(out)
}

fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// The identity of a row, its columns joined.
fn key_of(spec: &Spec, row: &Value) -> String {
    spec.ident
        .iter()
        .map(|c| text_of(&row[*c]))
        .collect::<Vec<_>>()
        .join("\u{1f}")
}

fn grouped<'a>(spec: &Spec, rows: &'a [Value]) -> BTreeMap<String, Vec<&'a Value>> {
    let mut out: BTreeMap<String, Vec<&Value>> = BTreeMap::new();
    for row in rows {
        out.entry(key_of(spec, row)).or_default().push(row);
    }
    out
}

/// A row as it is compared: without the columns the spec ignores.
fn normal(spec: &Spec, row: &Value) -> String {
    let mut row = row.clone();
    if let Some(map) = row.as_object_mut() {
        for c in spec.ignore {
            map.remove(*c);
        }
        if spec.timeline {
            map.remove("payload");
        }
    }
    row.to_string()
}

fn same(spec: &Spec, a: &[&Value], b: &[&Value]) -> bool {
    let norm = |rows: &[&Value]| {
        let mut v: Vec<String> = rows.iter().map(|r| normal(spec, r)).collect();
        v.sort();
        v
    };
    norm(a) == norm(b)
}

/// A timeline row kept for patching: its payload is replaced by the few keys a merge rewrites
/// (`_payload`, already in the image).
fn narrowed(spec: &Spec, row: &Value) -> Value {
    let mut row = row.clone();
    if spec.timeline
        && let Some(map) = row.as_object_mut()
    {
        map.remove("payload");
    }
    row
}

/// What a merge changed: the changed groups' rows before and after, per table.
#[derive(Debug, Default)]
pub(crate) struct Journal {
    pub(crate) before: Map<String, Value>,
    pub(crate) after: Map<String, Value>,
}

/// The groups whose rows differ between the two captures.
pub(crate) fn diff_images(specs: &[Spec], before: &Images, after: &Images) -> Journal {
    let mut journal = Journal::default();
    let empty = Vec::new();
    for spec in specs {
        let b_rows = before.get(spec.table).unwrap_or(&empty);
        let a_rows = after.get(spec.table).unwrap_or(&empty);
        let (b, a) = (grouped(spec, b_rows), grouped(spec, a_rows));
        let keys: BTreeSet<&String> = b.keys().chain(a.keys()).collect();
        let (mut b_out, mut a_out) = (Vec::new(), Vec::new());
        let none: Vec<&Value> = Vec::new();
        for key in keys {
            let (bg, ag) = (b.get(key).unwrap_or(&none), a.get(key).unwrap_or(&none));
            if same(spec, bg, ag) {
                continue;
            }
            // A deleted row keeps every column (it is inserted again); a kept one only what a
            // patch writes.
            let patch = !ag.is_empty();
            for r in bg {
                b_out.push(if patch {
                    narrowed(spec, r)
                } else {
                    (*r).clone()
                });
            }
            for r in ag {
                a_out.push(narrowed(spec, r));
            }
        }
        if !b_out.is_empty() {
            journal
                .before
                .insert(spec.table.to_owned(), Value::Array(b_out));
        }
        if !a_out.is_empty() {
            journal
                .after
                .insert(spec.table.to_owned(), Value::Array(a_out));
        }
    }
    journal
}

async fn survivor_image(tx: &mut Tx, kind: Kind, id: Uuid) -> Result<Value, Failure> {
    let sql = format!(
        "SELECT to_jsonb(t) FROM crm.{} t WHERE t.id = $1",
        kind.table()
    );
    let image: Option<Value> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
    Ok(image.unwrap_or(Value::Null))
}

/// The survivor's fields that differ between two images, as `(before, after)` entries
/// `{id, field, value}`.
fn field_changes(kind: Kind, id: Uuid, before: &Value, after: &Value) -> (Vec<Value>, Vec<Value>) {
    let (mut b, mut a) = (Vec::new(), Vec::new());
    let mut note = |field: String, was: &Value, now: &Value| {
        if was != now {
            b.push(json!({"id": id, "field": field, "value": was}));
            a.push(json!({"id": id, "field": field, "value": now}));
        }
    };
    for f in kind.fields() {
        note((*f).to_owned(), &before[*f], &after[*f]);
    }
    let (cb, ca) = (before["custom"].as_object(), after["custom"].as_object());
    let keys: BTreeSet<&String> = cb.into_iter().chain(ca).flat_map(Map::keys).collect();
    for k in keys {
        let was = cb.and_then(|m| m.get(k)).unwrap_or(&Value::Null);
        let now = ca.and_then(|m| m.get(k)).unwrap_or(&Value::Null);
        note(format!("custom.{k}"), was, now);
    }
    (b, a)
}

/// Records what a merge changes, to undo it: started before the first change, finished after the
/// last one, in the merge's transaction.
pub(crate) struct Recorder {
    kind: Kind,
    loser: Uuid,
    survivor: Uuid,
    images: Images,
    fields: Value,
}

impl Recorder {
    pub(crate) async fn start(
        tx: &mut Tx,
        kind: Kind,
        loser: Uuid,
        survivor: Uuid,
    ) -> Result<Self, Failure> {
        Ok(Self {
            kind,
            loser,
            survivor,
            images: capture(tx, kind.specs(), [loser, survivor]).await?,
            fields: survivor_image(tx, kind, survivor).await?,
        })
    }

    /// Writes `format`, `before`, `after` and `deal_graph` into the record's `moved`.
    pub(crate) async fn finish(
        self,
        tx: &mut Tx,
        moved: &mut Moved,
        deal_graph: Vec<Value>,
    ) -> Result<(), Failure> {
        let after = capture(tx, self.kind.specs(), [self.loser, self.survivor]).await?;
        let mut journal = diff_images(self.kind.specs(), &self.images, &after);
        let fields = survivor_image(tx, self.kind, self.survivor).await?;
        let (b, a) = field_changes(self.kind, self.survivor, &self.fields, &fields);
        if !b.is_empty() {
            journal
                .before
                .insert(self.kind.table().to_owned(), Value::Array(b));
            journal
                .after
                .insert(self.kind.table().to_owned(), Value::Array(a));
        }
        moved.set_undo(journal.before, journal.after, deal_graph);
        Ok(())
    }
}

// ------------------------------------------------------------------------------- the outcome

/// What an undo did.
#[derive(Debug, Default)]
struct Outcome {
    restored: BTreeMap<String, u64>,
    kept: Vec<Value>,
    groups: Vec<Restored>,
}

/// A group an undo wrote back.
#[derive(Debug)]
struct Restored {
    table: &'static str,
    key: String,
    before: Vec<Value>,
    after: Vec<Value>,
}

impl Outcome {
    fn restored(&mut self, table: &str, n: u64) {
        if n > 0 {
            *self.restored.entry(table.to_owned()).or_default() += n;
        }
    }

    fn keep(&mut self, table: &str, id: Option<Uuid>, key: Option<String>, reason: &str) {
        let mut entry = Map::new();
        entry.insert("table".into(), json!(table));
        if let Some(id) = id {
            entry.insert("id".into(), json!(id));
        }
        if let Some(key) = key {
            entry.insert("key".into(), json!(key));
        }
        entry.insert("reason".into(), json!(reason));
        self.kept.push(Value::Object(entry));
    }

    fn keep_field(&mut self, table: &str, id: Uuid, field: &str, reason: &str) {
        self.kept
            .push(json!({"table": table, "id": id, "field": field, "reason": reason}));
    }

    /// A group of `spec` kept as it is: its id when it is a single id, else its key (never a
    /// person's address).
    fn keep_group(&mut self, spec: &Spec, key: &str, reason: &str) {
        let parts: Vec<&str> = key.split('\u{1f}').collect();
        let single = match parts.as_slice() {
            [one] => Uuid::parse_str(one).ok(),
            _ => None,
        };
        if let Some(id) = single {
            self.keep(spec.table, Some(id), None, reason);
        } else if spec.table == "person_email" || key.is_empty() {
            self.keep(spec.table, None, None, reason);
        } else {
            self.keep(spec.table, None, Some(parts.join(":")), reason);
        }
    }

    fn result(&self) -> Value {
        json!({"restored": self.restored, "kept": self.kept})
    }
}

// ------------------------------------------------------------------------------- the helpers

/// A violated key or check: the restore would break something that changed since the merge.
fn is_conflict(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .and_then(sqlx::error::DatabaseError::code)
        .is_some_and(|code| code.starts_with("23"))
}

async fn savepoint(tx: &mut Tx) -> Result<(), Failure> {
    sqlx::query("SAVEPOINT crm_undo").execute(&mut **tx).await?;
    Ok(())
}

async fn rollback_savepoint(tx: &mut Tx) -> Result<(), Failure> {
    sqlx::query("ROLLBACK TO SAVEPOINT crm_undo")
        .execute(&mut **tx)
        .await?;
    sqlx::query("RELEASE SAVEPOINT crm_undo")
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Ends the savepoint: released on success, rolled back on a conflict (`None`); anything else is
/// an error of the transaction.
async fn release<T>(tx: &mut Tx, result: Result<T, sqlx::Error>) -> Result<Option<T>, Failure> {
    match result {
        Ok(value) => {
            sqlx::query("RELEASE SAVEPOINT crm_undo")
                .execute(&mut **tx)
                .await?;
            Ok(Some(value))
        }
        Err(e) if is_conflict(&e) => {
            rollback_savepoint(tx).await?;
            Ok(None)
        }
        Err(e) => Err(e.into()),
    }
}

fn ids_of(list: Option<&Value>) -> Vec<Uuid> {
    list.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().and_then(|s| s.parse().ok()))
        .collect()
}

fn rows_in(map: &Value, table: &str) -> Vec<Value> {
    map[table].as_array().cloned().unwrap_or_default()
}

/// The columns of `crm.<table>` that can be written.
async fn columns_of(tx: &mut Tx, table: &str) -> Result<BTreeSet<String>, Failure> {
    let cols: Vec<String> = sqlx::query_scalar(
        "SELECT a.attname::text FROM pg_attribute a \
         WHERE a.attrelid = ('crm.' || $1)::regclass AND a.attnum > 0 AND NOT a.attisdropped \
           AND a.attgenerated = ''",
    )
    .bind(table)
    .fetch_all(&mut **tx)
    .await?;
    Ok(cols.into_iter().collect())
}

/// The row's identity columns as text, for `WHERE (to_jsonb(t) ->> col) = $n`.
fn ident_values(spec: &Spec, row: &Value) -> Vec<String> {
    spec.ident.iter().map(|c| text_of(&row[*c])).collect()
}

async fn delete_group(
    tx: &mut Tx,
    spec: &Spec,
    ids: &[Uuid],
    values: &[String],
) -> Result<(), sqlx::Error> {
    let mut sql = format!(
        "DELETE FROM crm.{table} t WHERE t.{scope} = ANY($1)",
        table = spec.table,
        scope = spec.scope
    );
    for (i, c) in spec.ident.iter().enumerate() {
        sql.push_str(&format!(" AND (to_jsonb(t) ->> '{c}') = ${}", i + 2));
    }
    let mut q = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(ids);
    for v in values {
        q = q.bind(v.clone());
    }
    q.execute(&mut **tx).await?;
    Ok(())
}

async fn insert_row(tx: &mut Tx, spec: &Spec, row: &Value) -> Result<(), sqlx::Error> {
    let sql = format!(
        "INSERT INTO crm.{table} SELECT * FROM jsonb_populate_record(NULL::crm.{table}, $1)",
        table = spec.table
    );
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(row)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn patch_row(
    tx: &mut Tx,
    spec: &Spec,
    columns: &BTreeSet<String>,
    row: &Value,
    now: Timestamp,
) -> Result<(), sqlx::Error> {
    let Some(map) = row.as_object() else {
        return Ok(());
    };
    let mut sets: Vec<String> = map
        .keys()
        .filter(|c| {
            columns.contains(*c)
                && !spec.ident.contains(&c.as_str())
                && !spec.ignore.contains(&c.as_str())
                && c.as_str() != "payload"
        })
        .map(|c| format!("{c} = r.{c}"))
        .collect();
    if spec.table == "deal" {
        sets.push("version = t.version + 1".to_owned());
        sets.push("updated_at = $2".to_owned());
    }
    if sets.is_empty() {
        return Ok(());
    }
    let key = spec
        .ident
        .iter()
        .map(|c| format!("t.{c} = r.{c}"))
        .collect::<Vec<_>>()
        .join(" AND ");
    let sql = format!(
        "UPDATE crm.{table} t SET {sets} FROM jsonb_populate_record(NULL::crm.{table}, $1) r \
         WHERE {key}",
        table = spec.table,
        sets = sets.join(", ")
    );
    let mut q = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(row);
    if spec.table == "deal" {
        q = q.bind(now);
    }
    q.execute(&mut **tx).await?;
    Ok(())
}

/// Puts back the payload keys a merge rewrote on a timeline item.
async fn patch_payload(
    tx: &mut Tx,
    id: &str,
    before: &Value,
    after: &Value,
) -> Result<(), sqlx::Error> {
    for k in PAYLOAD_KEYS {
        let (was, now) = (&before["_payload"][k], &after["_payload"][k]);
        if was == now {
            continue;
        }
        if let Some(text) = was.as_str() {
            sqlx::query(
                "UPDATE crm.timeline_item \
                 SET payload = payload || jsonb_build_object($2::text, $3::text) \
                 WHERE id::text = $1",
            )
            .bind(id)
            .bind(k)
            .bind(text)
            .execute(&mut **tx)
            .await?;
        } else {
            sqlx::query("UPDATE crm.timeline_item SET payload = payload - $2 WHERE id::text = $1")
                .bind(id)
                .bind(k)
                .execute(&mut **tx)
                .await?;
        }
    }
    Ok(())
}

async fn apply_group(
    tx: &mut Tx,
    spec: &Spec,
    columns: &BTreeSet<String>,
    ids: &[Uuid],
    before: &[&Value],
    after: &[&Value],
    now: Timestamp,
) -> Result<(), sqlx::Error> {
    let Some(sample) = before.first().or(after.first()) else {
        return Ok(());
    };
    match spec.mode {
        Mode::Replace => {
            delete_group(tx, spec, ids, &ident_values(spec, sample)).await?;
            for row in before {
                insert_row(tx, spec, row).await?;
            }
        }
        Mode::Patch => {
            if before.is_empty() {
                // Created by the merge: it goes.
                for row in after {
                    delete_group(tx, spec, ids, &ident_values(spec, row)).await?;
                }
            } else if after.is_empty() {
                // Deleted by the merge: it comes back in full.
                for row in before {
                    insert_row(tx, spec, row).await?;
                }
            } else {
                for row in before {
                    patch_row(tx, spec, columns, row, now).await?;
                    if spec.timeline
                        && let Some(a) = after.iter().find(|a| a["id"] == row["id"])
                    {
                        patch_payload(tx, &text_of(&row["id"]), row, a).await?;
                    }
                }
            }
        }
    }
    Ok(())
}

// ------------------------------------------------------------------------------- the record

struct Record {
    entity: String,
    from_id: Uuid,
    into_id: Uuid,
    snapshot: Value,
    moved: Value,
    choices: Value,
    at: Timestamp,
    undone: bool,
}

async fn read_record(tx: &mut Tx, id: Uuid) -> Result<Option<Record>, Failure> {
    let row = sqlx::query(
        "SELECT entity, from_id, into_id, snapshot, moved, choices, at, \
                undone_at IS NOT NULL AS undone \
         FROM crm.merge_record WHERE id = $1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row
        .map(|r| {
            Ok::<_, sqlx::Error>(Record {
                entity: r.try_get("entity")?,
                from_id: r.try_get("from_id")?,
                into_id: r.try_get("into_id")?,
                snapshot: r.try_get("snapshot")?,
                moved: r.try_get("moved")?,
                choices: r.try_get("choices")?,
                at: r.try_get("at")?,
                undone: r.try_get("undone")?,
            })
        })
        .transpose()?)
}

fn window_end(at: Timestamp) -> Result<Timestamp, Failure> {
    at.as_jiff()
        .checked_add(jiff::SignedDuration::from_hours(
            24 * super::MERGE_RECORD_DAYS,
        ))
        .map(Timestamp::from_jiff)
        .map_err(|_| unavailable("merge window").into())
}

/// The numbered key of a company or person.
async fn key_of_row(tx: &mut Tx, kind: Kind, id: Uuid) -> Result<String, Failure> {
    let prefix = match kind {
        Kind::Company => "C",
        Kind::Person => "P",
    };
    let sql = format!("SELECT number FROM crm.{} WHERE id = $1", kind.table());
    let number: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .fetch_one(&mut **tx)
        .await?;
    Ok(format!("{prefix}-{number}"))
}

/// What the undo leaves to rebuild or tell.
struct Followups {
    loser_restored: bool,
    /// `(field, value after the merge, value restored)`.
    survivor_fields: Vec<(String, Value, Value)>,
    tombstones: Vec<Uuid>,
    contacts_before: BTreeMap<Uuid, Vec<String>>,
}

// ------------------------------------------------------------------------------- the service

impl Service {
    /// Restores the CRM's rows for a merge the Directory undid: the rows the merge's record
    /// lists, only while they are as the merge left them (module documentation). Returns
    /// whether it restored something: a record the CRM does not have (it never applied that
    /// merge) or has already undone is left as it is. Takes the shared merge and erasure lock, so
    /// it waits for a running erasure.
    pub(crate) async fn apply_directory_unmerge(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        undo: DirectoryUnmerge,
    ) -> Result<bool, Failure> {
        sqlx::query("SET LOCAL statement_timeout = '60s'")
            .execute(&mut **tx)
            .await?;
        lock_merge_shared(tx).await?;
        // The same per-record lock as the merge's apply: the record is looked for only once a
        // merge in flight has committed or an undone merge is known to be skipped.
        super::merge::lock_merge_record(tx, undo.record).await?;
        let Some(record) = read_record(tx, undo.record).await? else {
            return Ok(false);
        };
        let kind = match (record.entity.as_str(), undo.kind) {
            ("company", EntityKind::Organization) => Kind::Company,
            ("person", EntityKind::Person) => Kind::Person,
            _ => return Ok(false),
        };
        if record.undone || record.from_id != undo.loser || record.into_id != undo.survivor {
            return Ok(false);
        }
        let ids = sorted(record.from_id, record.into_id);
        let lock = format!(
            "SELECT id FROM crm.{} WHERE id = ANY($1) ORDER BY id FOR UPDATE",
            kind.table()
        );
        sqlx::query(sqlx::AssertSqlSafe(lock))
            .bind(ids.as_slice())
            .fetch_all(&mut **tx)
            .await?;
        if kind == Kind::Company {
            for id in ids {
                self.lock_aggregates(tx, id).await?;
            }
        }
        let mut out = Outcome::default();
        self.undo_merge(tx, cx, kind, &record, &mut out).await?;
        sqlx::query("UPDATE crm.merge_record SET undone_at = $2, undo_result = $3 WHERE id = $1")
            .bind(undo.record)
            .bind(cx.now())
            .bind(out.result())
            .execute(&mut **tx)
            .await?;
        Ok(true)
    }

    async fn undo_merge(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        kind: Kind,
        record: &Record,
        out: &mut Outcome,
    ) -> Result<(), Failure> {
        let (loser, survivor) = (record.from_id, record.into_id);
        let ids = [loser, survivor];
        let format2 = record.moved["format"] == json!(2);
        let loser_key = key_of_row(tx, kind, loser).await?;
        let survivor_key = key_of_row(tx, kind, survivor).await?;
        let (before, after) = (&record.moved["before"], &record.moved["after"]);

        // The companies whose contact list a person merge changes: their lists before.
        let mut contacts_before: BTreeMap<Uuid, Vec<String>> = BTreeMap::new();
        if kind == Kind::Person && format2 {
            let company_ids: BTreeSet<Uuid> = rows_in(before, "affiliation")
                .iter()
                .chain(&rows_in(after, "affiliation"))
                .filter_map(|r| r["company_id"].as_str().and_then(|s| s.parse().ok()))
                .collect();
            for id in company_ids {
                contacts_before.insert(id, super::people::contact_keys(tx, id).await?);
            }
        }

        // The loser's own row, and the tombstones that pointed at it.
        let loser_restored = self.restore_loser(tx, cx, kind, record, out).await?;
        let tombstones = restore_tombstones(tx, cx, kind, record, out).await?;

        // The deals the merge folded into another: the graph first, so a deal whose graph
        // cannot be restored stays merged in the CRM as well.
        let mut skip: BTreeSet<String> = BTreeSet::new();
        if kind == Kind::Company {
            self.undo_deal_graph(tx, record, format2, &mut skip, out)
                .await?;
        }

        let mut survivor_fields = Vec::new();
        if format2 {
            let now = cx.now();
            for spec in kind.specs() {
                let (b, a) = (rows_in(before, spec.table), rows_in(after, spec.table));
                restore_table(tx, spec, &ids, &b, &a, &skip, now, out).await?;
            }
            survivor_fields = restore_fields(
                tx,
                cx,
                kind,
                survivor,
                &rows_in(before, kind.table()),
                &rows_in(after, kind.table()),
                out,
            )
            .await?;
        } else {
            legacy_moves(tx, kind, record, out).await?;
        }
        self.restore_matches(tx, record, &loser_key, &survivor_key, out)
            .await?;

        // What the restore leaves to rebuild or tell: the deals' graph links and events, the
        // works-at links, the accounts' weekly items, the summaries, the Directory's copy and
        // the v1 events.
        self.after_restore(
            tx,
            cx,
            kind,
            record,
            &Followups {
                loser_restored,
                survivor_fields,
                tombstones,
                contacts_before,
            },
            out,
        )
        .await
    }

    /// The loser's row, from the snapshot, while it is still merged into the survivor.
    async fn restore_loser(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        kind: Kind,
        record: &Record,
        out: &mut Outcome,
    ) -> Result<bool, Failure> {
        let (loser, survivor) = (record.from_id, record.into_id);
        let sql = format!(
            "SELECT status, merged_into_id FROM crm.{} WHERE id = $1",
            kind.table()
        );
        let current: Option<(String, Option<Uuid>)> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(loser)
            .fetch_optional(&mut **tx)
            .await?;
        let Some((status, merged_into)) = current else {
            out.keep(kind.table(), Some(loser), None, "deleted_after_merge");
            return Ok(false);
        };
        if status != "merged" || merged_into != Some(survivor) {
            out.keep(kind.table(), Some(loser), None, "changed_after_merge");
            return Ok(false);
        }
        let image = &record.snapshot["from"][kind.table()];
        if !image.is_object() {
            out.keep(kind.table(), Some(loser), None, "no_before_image");
            return Ok(false);
        }
        let sets = kind
            .loser_columns()
            .iter()
            .filter(|c| image.get(**c).is_some())
            .map(|c| format!("{c} = r.{c}"))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "UPDATE crm.{table} t SET {sets}, version = t.version + 1, updated_at = $2, \
             updated_by = $3, updated_via = $4 \
             FROM jsonb_populate_record(NULL::crm.{table}, $5) r WHERE t.id = $1",
            table = kind.table()
        );
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(loser)
            .bind(cx.now())
            .bind(cx.actor().user_id().as_uuid())
            .bind(serde_json::to_value(cx.actor()).map_err(unavailable)?)
            .bind(image)
            .execute(&mut **tx)
            .await?;
        out.restored(kind.table(), 1);
        Ok(true)
    }

    /// The graph trail of every deal the merge folded: the deal comes back in the graph, or, when
    /// that cannot be done, stays folded (its group is skipped and listed).
    async fn undo_deal_graph(
        &self,
        tx: &mut Tx,
        record: &Record,
        format2: bool,
        skip: &mut BTreeSet<String>,
        out: &mut Outcome,
    ) -> Result<(), Failure> {
        if !format2 {
            // Written before the trail was recorded: the deals stay merged.
            for id in ids_of_choices(&record.choices) {
                out.keep("deal", Some(id), None, "no_graph_trail");
            }
            return Ok(());
        }
        let undo_until = window_end(record.at)?;
        for entry in record.moved["deal_graph"].as_array().into_iter().flatten() {
            let (Some(other), Some(winner)) = (
                entry["loser"].as_str().and_then(|s| s.parse::<Uuid>().ok()),
                entry["winner"]
                    .as_str()
                    .and_then(|s| s.parse::<Uuid>().ok()),
            ) else {
                continue;
            };
            let Ok(trail) = serde_json::from_value::<MergeTrail>(entry["trail"].clone()) else {
                skip.insert(other.to_string());
                out.keep("deal", Some(other), None, "no_graph_trail");
                continue;
            };
            // Only a deal still folded into the same deal.
            let still: Option<(String, Option<Uuid>)> =
                sqlx::query_as("SELECT status, merged_into_id FROM crm.deal WHERE id = $1")
                    .bind(other)
                    .fetch_optional(&mut **tx)
                    .await?;
            if still != Some(("merged".to_owned(), Some(winner))) {
                continue;
            }
            savepoint(tx).await?;
            let result = self
                .deps
                .graph
                .unmerge(
                    tx,
                    &Unmerge {
                        loser: other,
                        winner,
                        trail: &trail,
                        undo_until,
                    },
                )
                .await;
            match result {
                Ok(_) => {
                    sqlx::query("RELEASE SAVEPOINT crm_undo")
                        .execute(&mut **tx)
                        .await?;
                }
                Err(
                    GraphError::UnmergeConflict(_)
                    | GraphError::UnmergeWindowClosed
                    | GraphError::NotFound
                    | GraphError::NotOwner { .. }
                    | GraphError::Invalid(_),
                ) => {
                    rollback_savepoint(tx).await?;
                    skip.insert(other.to_string());
                    out.keep("deal", Some(other), None, "graph_conflict");
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    /// The match overrides and decisions that named the loser go back to its key while they
    /// still name the survivor's.
    async fn restore_matches(
        &self,
        tx: &mut Tx,
        record: &Record,
        loser_key: &str,
        survivor_key: &str,
        out: &mut Outcome,
    ) -> Result<(), Failure> {
        for (key, column) in [
            ("match_override", "target_ref"),
            ("match_decision", "result_ref"),
        ] {
            let wanted = ids_of(record.moved.get(key));
            if wanted.is_empty() {
                continue;
            }
            let sql = format!(
                "UPDATE crm.{key} SET {column} = $2 WHERE id = ANY($1) AND {column} = $3 \
                 RETURNING id"
            );
            let back: Vec<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .bind(&wanted)
                .bind(loser_key)
                .bind(survivor_key)
                .fetch_all(&mut **tx)
                .await?;
            out.restored(key, count(back.len()));
            for id in wanted.iter().filter(|id| !back.contains(id)) {
                out.keep(key, Some(*id), None, "changed_after_merge");
            }
            if key == "match_override" && !back.is_empty() {
                rules::mirror_overrides(tx, self.dir(), &back).await?;
            }
        }
        Ok(())
    }
}

fn ids_of_choices(choices: &Value) -> Vec<Uuid> {
    choices["deals"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| d["merged"].as_str().and_then(|s| s.parse().ok()))
        .collect()
}

/// The earlier tombstones that pointed at the loser go back to it while they still point at the
/// survivor.
async fn restore_tombstones(
    tx: &mut Tx,
    cx: &Ctx,
    kind: Kind,
    record: &Record,
    out: &mut Outcome,
) -> Result<Vec<Uuid>, Failure> {
    let key = format!("{}_merged_into", kind.table());
    let wanted = ids_of(record.moved.get(&key));
    if wanted.is_empty() {
        return Ok(wanted);
    }
    let sql = format!(
        "UPDATE crm.{table} SET merged_into_id = $2, updated_at = $4 \
         WHERE id = ANY($1) AND merged_into_id = $3 RETURNING id",
        table = kind.table()
    );
    let back: Vec<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .bind(&wanted)
        .bind(record.from_id)
        .bind(record.into_id)
        .bind(cx.now())
        .fetch_all(&mut **tx)
        .await?;
    out.restored(&key, count(back.len()));
    for id in wanted.iter().filter(|id| !back.contains(id)) {
        out.keep(&key, Some(*id), None, "changed_after_merge");
    }
    Ok(back)
}

/// Whether a row whose identity is global (a deal, a domain, a timeline item) still exists, now
/// outside the two records.
async fn moved_away(tx: &mut Tx, spec: &Spec, sample: Option<&&Value>) -> Result<bool, Failure> {
    let global = spec.mode == Mode::Patch
        || matches!(
            spec.table,
            "company_domain" | "company_account" | "company_suggestion" | "revenue_customer"
        );
    let Some(sample) = sample else {
        return Ok(false);
    };
    if !global {
        return Ok(false);
    }
    let mut sql = format!(
        "SELECT EXISTS (SELECT 1 FROM crm.{} t WHERE true",
        spec.table
    );
    for (i, c) in spec.ident.iter().enumerate() {
        sql.push_str(&format!(" AND (to_jsonb(t) ->> '{c}') = ${}", i + 1));
    }
    sql.push(')');
    let mut q = sqlx::query_scalar(sqlx::AssertSqlSafe(sql));
    for v in ident_values(spec, sample) {
        q = q.bind(v);
    }
    Ok(q.fetch_one(&mut **tx).await?)
}

/// Writes back the changed groups of one table that are still as the merge left them.
#[allow(clippy::too_many_arguments)]
async fn restore_table(
    tx: &mut Tx,
    spec: &Spec,
    ids: &[Uuid; 2],
    before: &[Value],
    after: &[Value],
    skip: &BTreeSet<String>,
    now: Timestamp,
    out: &mut Outcome,
) -> Result<(), Failure> {
    if before.is_empty() && after.is_empty() {
        return Ok(());
    }
    let columns = columns_of(tx, spec.table).await?;
    let current_rows = rows_of(tx, spec, ids).await?;
    let (b, a, c) = (
        grouped(spec, before),
        grouped(spec, after),
        grouped(spec, &current_rows),
    );
    let keys: BTreeSet<&String> = b.keys().chain(a.keys()).collect();
    let none: Vec<&Value> = Vec::new();
    for key in keys {
        let (bg, ag) = (b.get(key).unwrap_or(&none), a.get(key).unwrap_or(&none));
        let cg = c.get(key).unwrap_or(&none);
        if spec.table == "deal" && skip.contains(key) {
            out.keep_group(spec, key, "graph_conflict");
            continue;
        }
        if !same(spec, cg, ag) {
            // A row that left the two records (moved to another company) is changed, not gone.
            let reason =
                if cg.is_empty() && !moved_away(tx, spec, bg.first().or(ag.first())).await? {
                    "deleted_after_merge"
                } else {
                    "changed_after_merge"
                };
            out.keep_group(spec, key, reason);
            continue;
        }
        savepoint(tx).await?;
        let result = apply_group(tx, spec, &columns, ids, bg, ag, now).await;
        if release(tx, result).await?.is_some() {
            out.restored(spec.table, 1);
            out.groups.push(Restored {
                table: spec.table,
                key: key.clone(),
                before: bg.iter().map(|r| (*r).clone()).collect(),
                after: ag.iter().map(|r| (*r).clone()).collect(),
            });
        } else {
            out.keep_group(spec, key, "conflict_after_merge");
        }
    }
    Ok(())
}

/// The survivor's fields the merge changed, back while unchanged since. Returns what it
/// restored: `(field, value after the merge, value restored)`.
async fn restore_fields(
    tx: &mut Tx,
    cx: &Ctx,
    kind: Kind,
    survivor: Uuid,
    before: &[Value],
    after: &[Value],
    out: &mut Outcome,
) -> Result<Vec<(String, Value, Value)>, Failure> {
    if after.is_empty() {
        return Ok(Vec::new());
    }
    let current = survivor_image(tx, kind, survivor).await?;
    let mut custom = current["custom"].as_object().cloned().unwrap_or_default();
    let mut custom_changed = false;
    let mut restored = Vec::new();
    for a in after {
        let Some(field) = a["field"].as_str() else {
            continue;
        };
        let Some(b) = before.iter().find(|b| b["field"] == a["field"]) else {
            continue;
        };
        let now = match field.strip_prefix("custom.") {
            Some(k) => custom.get(k).cloned().unwrap_or(Value::Null),
            None => current[field].clone(),
        };
        if now != a["value"] {
            out.keep_field(kind.table(), survivor, field, "changed_after_merge");
            continue;
        }
        if let Some(k) = field.strip_prefix("custom.") {
            if b["value"].is_null() {
                custom.remove(k);
            } else {
                custom.insert(k.to_owned(), b["value"].clone());
            }
            custom_changed = true;
        } else if kind.fields().contains(&field) {
            let sql = format!(
                "UPDATE crm.{table} t SET {field} = r.{field} \
                 FROM jsonb_populate_record(NULL::crm.{table}, \
                      jsonb_build_object($2::text, $3::jsonb)) r \
                 WHERE t.id = $1",
                table = kind.table()
            );
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(survivor)
                .bind(field)
                .bind(&b["value"])
                .execute(&mut **tx)
                .await?;
        } else {
            continue;
        }
        restored.push((field.to_owned(), a["value"].clone(), b["value"].clone()));
    }
    if custom_changed {
        let sql = format!("UPDATE crm.{} SET custom = $2 WHERE id = $1", kind.table());
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(survivor)
            .bind(Value::Object(custom))
            .execute(&mut **tx)
            .await?;
    }
    if !restored.is_empty() {
        let sql = format!(
            "UPDATE crm.{} SET version = version + 1, updated_at = $2, updated_by = $3, \
             updated_via = $4 WHERE id = $1",
            kind.table()
        );
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(survivor)
            .bind(cx.now())
            .bind(cx.actor().user_id().as_uuid())
            .bind(serde_json::to_value(cx.actor()).map_err(unavailable)?)
            .execute(&mut **tx)
            .await?;
        out.restored(&format!("{}_field", kind.table()), count(restored.len()));
    }
    Ok(restored)
}

// ------------------------------------------------------------------------- the older records

/// A foreign key a merge moved, with the record's list that names the moved rows: the moved key,
/// the table, the column and the expression that identifies a row in the list.
type Legacy = (&'static str, &'static str, &'static str, &'static str);

const LEGACY_COMPANY: &[Legacy] = &[
    ("deal", "deal", "company_id", "t.id::text"),
    ("company_domain", "company_domain", "company_id", "t.domain"),
    (
        "company_account",
        "company_account",
        "company_id",
        "t.namespace || ':' || t.account_id",
    ),
    (
        "linked_task",
        "linked_task",
        "company_id",
        "t.task_id::text",
    ),
    (
        "company_suggestion",
        "company_suggestion",
        "company_id",
        "t.domain",
    ),
    (
        "revenue_customer",
        "revenue_customer",
        "company_id",
        "t.source_id || ':' || t.customer_ref",
    ),
    ("timeline_item", "timeline_item", "company_id", "t.id::text"),
    (
        "affiliation",
        "affiliation",
        "company_id",
        "t.person_id::text",
    ),
];

const LEGACY_PERSON: &[Legacy] = &[
    ("person_email", "person_email", "person_id", "t.email"),
    ("timeline_item", "timeline_item", "person_id", "t.id::text"),
    (
        "affiliation",
        "affiliation",
        "person_id",
        "t.company_id::text",
    ),
];

/// The moved keys an older record lists that nothing can reverse from an id.
const LEGACY_UNRECORDED: &[&str] = &[
    "demoted_primary_contact",
    "affiliation_merged",
    "signal_fire",
    "person_touch",
];

/// What an id list allows: a foreign key goes back while it still names the survivor; the rest
/// is listed.
async fn legacy_moves(
    tx: &mut Tx,
    kind: Kind,
    record: &Record,
    out: &mut Outcome,
) -> Result<(), Failure> {
    let (loser, survivor) = (record.from_id, record.into_id);
    let table = match kind {
        Kind::Company => LEGACY_COMPANY,
        Kind::Person => LEGACY_PERSON,
    };
    for (moved_key, table, fk, ident) in table {
        let listed: Vec<String> = record.moved[*moved_key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        if listed.is_empty() {
            continue;
        }
        let sql = format!(
            "UPDATE crm.{table} t SET {fk} = $1 WHERE t.{fk} = $2 AND {ident} = ANY($3) \
             RETURNING {ident}"
        );
        savepoint(tx).await?;
        let result: Result<Vec<String>, sqlx::Error> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(loser)
            .bind(survivor)
            .bind(&listed)
            .fetch_all(&mut **tx)
            .await;
        let Some(back) = release(tx, result).await? else {
            out.keep(moved_key, None, None, "conflict_after_merge");
            continue;
        };
        out.restored(moved_key, count(back.len()));
        for id in listed.iter().filter(|id| !back.contains(id)) {
            let parsed = Uuid::parse_str(id).ok();
            let key = (parsed.is_none() && *moved_key != "person_email").then(|| id.clone());
            out.keep(moved_key, parsed, key, "changed_after_merge");
        }
    }
    for key in LEGACY_UNRECORDED {
        if record.moved.get(*key).is_some_and(|v| !v.is_null()) {
            out.keep(key, None, None, "no_before_image");
        }
    }
    // The survivor's fields the merge changed cannot be told without a before-image.
    for (field, side) in record.choices["applied"].as_object().into_iter().flatten() {
        if side == "loser" {
            out.keep_field(kind.table(), survivor, field, "no_before_image");
        }
    }
    Ok(())
}

// -------------------------------------------------------------------------- after the restore

impl Service {
    /// The derived rows, the Directory's copy and the events after a restore.
    #[allow(clippy::too_many_lines)]
    async fn after_restore(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        kind: Kind,
        record: &Record,
        follow: &Followups,
        out: &mut Outcome,
    ) -> Result<(), Failure> {
        let (loser, survivor) = (record.from_id, record.into_id);
        let groups = std::mem::take(&mut out.groups);

        // Deals: the graph link to the company, and an event for each one whose status or
        // company changed.
        for g in groups.iter().filter(|g| g.table == "deal") {
            self.deal_restored(tx, g).await?;
        }

        // Works-at links of the affiliations that were written back.
        let mut pairs: BTreeSet<(Uuid, Uuid)> = BTreeSet::new();
        for g in groups.iter().filter(|g| g.table == "affiliation") {
            for row in g.before.iter().chain(&g.after) {
                if let (Some(p), Some(c)) = (
                    row["person_id"].as_str().and_then(|s| s.parse().ok()),
                    row["company_id"].as_str().and_then(|s| s.parse().ok()),
                ) {
                    pairs.insert((p, c));
                }
            }
        }
        let mut people: BTreeSet<Uuid> = BTreeSet::new();
        for (person, company) in pairs {
            let current: Option<bool> = sqlx::query_scalar(
                "SELECT is_current FROM crm.affiliation WHERE person_id = $1 AND company_id = $2",
            )
            .bind(person)
            .bind(company)
            .fetch_optional(&mut **tx)
            .await?;
            self.sync_works_at(tx, person, company, current.unwrap_or(false))
                .await?;
            people.insert(person);
        }

        // The accounts' weekly items and the summaries of both companies.
        if kind == Kind::Company {
            let mut later: BTreeSet<Uuid> = BTreeSet::from([loser, survivor]);
            for g in groups.iter().filter(|g| g.table == "company_account") {
                let mut parts = g.key.split('\u{1f}');
                if let (Some(namespace), Some(account_id)) = (parts.next(), parts.next()) {
                    let account = AccountRef {
                        namespace: namespace.to_owned(),
                        account_id: account_id.to_owned(),
                    };
                    self.rebuild_after_link_with(
                        tx,
                        &account,
                        &[loser, survivor],
                        &mut Refresh::Later(&mut later),
                    )
                    .await?;
                }
            }
            self.refresh_summaries(tx, &later.into_iter().collect::<Vec<_>>())
                .await?;
        }

        // The Directory's copy.
        match kind {
            Kind::Company => {
                for id in [loser, survivor] {
                    mirror::mirror_company(tx, self.dir(), id).await?;
                }
                for id in &follow.tombstones {
                    mirror::mirror_company_row(tx, self.dir(), *id).await?;
                }
                for id in &people {
                    mirror::mirror_person(tx, self.dir(), *id).await?;
                }
            }
            Kind::Person => {
                for id in [loser, survivor] {
                    mirror::mirror_person(tx, self.dir(), id).await?;
                }
                for id in &follow.tombstones {
                    mirror::mirror_person(tx, self.dir(), *id).await?;
                }
            }
        }

        // The v1 events.
        match kind {
            Kind::Company => self.company_events(tx, cx, record, follow, &groups).await,
            Kind::Person => self.person_events(tx, cx, record, follow, &groups).await,
        }
    }

    /// A restored deal: its `deal_of` link, and `crm.deal.updated` when its status or company
    /// changed.
    async fn deal_restored(&self, tx: &mut Tx, g: &Restored) -> Result<(), Failure> {
        let (Some(b), Some(a)) = (g.before.first(), g.after.first()) else {
            return Ok(());
        };
        let Ok(id) = g.key.parse::<Uuid>() else {
            return Ok(());
        };
        if b["status"] != "merged"
            && b["deleted_at"].is_null()
            && let Some(company) = b["company_id"].as_str().and_then(|s| s.parse().ok())
        {
            self.deps
                .graph
                .set_fk_link(tx, id, Some(company), "deal_of", "company_id")
                .await?;
        }
        let mut changes = BTreeMap::new();
        for column in ["status", "company_id"] {
            if b[column] != a[column] {
                changes.insert(
                    column.to_owned(),
                    FieldChange {
                        from: a[column].clone(),
                        to: b[column].clone(),
                    },
                );
            }
        }
        if changes.is_empty() {
            return Ok(());
        }
        let sql = format!("{} WHERE d.id = $1", repo::DEAL_SELECT);
        let Some(row) = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(id)
            .fetch_optional(&mut **tx)
            .await?
        else {
            return Ok(());
        };
        let deal: DealRow = repo::deal_of(&row)?;
        self.emit(
            tx,
            "crm.deal.updated",
            &deal.key(),
            deal.id,
            deal.version,
            &DealUpdatedV1 {
                company_id: deal.company_id,
                changes,
            },
            acl_snapshot(&deal.guard())?,
            super::deals::facets(&deal),
        )
        .await
    }

    async fn company_events(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        record: &Record,
        follow: &Followups,
        groups: &[Restored],
    ) -> Result<(), Failure> {
        let (loser, survivor) = (record.from_id, record.into_id);
        if follow.loser_restored
            && let Some(row) = repo::read_company_raw(tx, loser, false).await?
        {
            let mut changes = BTreeMap::new();
            changes.insert(
                "status".to_owned(),
                FieldChange {
                    from: json!("merged"),
                    to: json!(row.status),
                },
            );
            self.emit(
                tx,
                "crm.company.updated",
                &row.key(),
                row.id,
                row.version,
                &CompanyUpdatedV1 { changes },
                acl_snapshot(&row.guard())?,
                companies::facets(&row),
            )
            .await?;
        }
        let touched =
            !follow.survivor_fields.is_empty() || groups.iter().any(|g| g.table != "deal");
        if !touched {
            return Ok(());
        }
        let Some(mut row) = repo::read_company_raw(tx, survivor, true).await? else {
            return Ok(());
        };
        if follow.survivor_fields.is_empty() {
            // Only rows of other tables came back: the survivor's version still moves, as every
            // change of it does.
            row.version = super::next_version(row.version)?;
            row.updated_at = cx.now();
            row.updated_by = cx.actor().user_id().as_uuid();
            row.updated_via = serde_json::to_value(cx.actor()).map_err(unavailable)?;
            repo::save_company(tx, &row).await?;
        } else if let Some(fresh) = repo::read_company_raw(tx, survivor, false).await? {
            row = fresh;
        }
        let mut changes: BTreeMap<String, FieldChange> = follow
            .survivor_fields
            .iter()
            .map(|(field, from, to)| {
                (
                    field.clone(),
                    FieldChange {
                        from: from.clone(),
                        to: to.clone(),
                    },
                )
            })
            .collect();
        if groups.iter().any(|g| g.table == "company_domain") {
            let domains: Vec<String> = sqlx::query_scalar(
                "SELECT domain FROM crm.company_domain WHERE company_id = $1 \
                 ORDER BY is_primary DESC, domain",
            )
            .bind(survivor)
            .fetch_all(&mut **tx)
            .await?;
            changes.insert(
                "domains".to_owned(),
                FieldChange {
                    from: Value::Null,
                    to: json!(domains),
                },
            );
        }
        if !changes.is_empty() {
            self.emit(
                tx,
                "crm.company.updated",
                &row.key(),
                row.id,
                row.version,
                &CompanyUpdatedV1 { changes },
                acl_snapshot(&row.guard())?,
                companies::facets(&row),
            )
            .await?;
        }
        if follow.survivor_fields.iter().any(|(f, _, _)| f == "name") {
            self.mirror_titles(tx, cx, &row, true).await?;
        }
        Ok(())
    }

    async fn person_events(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        record: &Record,
        follow: &Followups,
        groups: &[Restored],
    ) -> Result<(), Failure> {
        let (loser, survivor) = (record.from_id, record.into_id);
        let fields: Vec<&str> = follow
            .survivor_fields
            .iter()
            .map(|(f, _, _)| f.as_str())
            .collect();
        for (id, is_loser) in [(loser, true), (survivor, false)] {
            let touched = if is_loser {
                follow.loser_restored
            } else {
                !fields.is_empty() || !groups.is_empty()
            };
            if !touched {
                continue;
            }
            let Some(row) = repo::read_person_raw(tx, id, false).await? else {
                continue;
            };
            let changes = PersonChangesV1 {
                status: (is_loser).then(|| FieldChange {
                    from: json!("merged"),
                    to: json!(row.status),
                }),
                name_changed: is_loser || fields.contains(&"full_name"),
                phone_changed: !is_loser && fields.contains(&"phone"),
                linkedin_changed: !is_loser && fields.contains(&"linkedin_url"),
                emails: None,
                companies: None,
                custom_keys: fields
                    .iter()
                    .filter_map(|f| f.strip_prefix("custom.").map(str::to_owned))
                    .collect(),
            };
            self.emit(
                tx,
                "crm.person.updated",
                &row.key(),
                row.id,
                row.version,
                &PersonUpdatedV1 { changes },
                acl_snapshot(&row.guard())?,
                Map::new(),
            )
            .await?;
        }
        // Companies whose contact list changed say so (person keys only).
        let system = wrapt_core::principal::Principal::system();
        for (company, keys) in &follow.contacts_before {
            let row =
                repo::read_company_any(tx, &system, repo::Which::Id(*company), true, true).await?;
            self.contacts_changed(tx, cx, &row, keys).await?;
        }
        Ok(())
    }
}
