//! The helpers every CRM write path calls, in its own transaction and after its own writes, to
//! keep the Directory's copy equal (design D5). They read the CRM's state of the entity, push
//! all of it through the handle (the Directory writes only what changed) and return the CRM's
//! `Failure`, so a failed mirror write rolls the whole transaction back.
//!
//! The CRM's transaction travels type-erased, as the `-api` crate cannot depend on the
//! database crate.

use std::any::Any;

use jiff::SignedDuration;
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_directory_api::{
    AssertRelation, DirectoryError, DirectoryWrites, EntityKind, IdentifierKind, MergeEntities,
    MergeMirror, OrganizationStatus, OrganizationUpsert, PersonStatus, RelationKind, TrashOutcome,
};

use super::snapshot::{self, AccountSelect, Select};
use crate::service::{Failure, MERGE_RECORD_DAYS, unavailable};

/// How far up a chain of merges a mirror walks to make sure the survivors exist.
const CHAIN: usize = 8;

impl From<DirectoryError> for Failure {
    fn from(error: DirectoryError) -> Self {
        match &error {
            DirectoryError::Transient(code) if code == "40001" => Self::Transient("40001"),
            DirectoryError::Transient(code) if code == "40P01" => Self::Transient("40P01"),
            _ => Self::Directory(error),
        }
    }
}

fn erased(tx: &mut Tx) -> &mut (dyn Any + Send) {
    tx
}

/// Takes a `FOR KEY SHARE` lock on the CRM row before its snapshot is read. It does not conflict
/// with the CRM's own `UPDATE`s (writers do not wait for each other), but it does conflict with
/// the back-fill's `FOR UPDATE`, so a live writer waits for an in-flight back-fill batch and
/// then reads (and mirrors) the row's newest state.
async fn share(tx: &mut Tx, table: &'static str, id: Uuid) -> Result<(), Failure> {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT 1 FROM crm.{table} WHERE id = $1 FOR KEY SHARE"
    )))
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(())
}

/// Mirrors a person: the row, the emails and the current affiliations. A merged person's
/// survivors are written first, so the Directory's foreign key from `merged_into` holds. Returns
/// whether the person was deleted in the CRM while another plugin still asserts it in the
/// Directory: its graph entity stays active then.
pub(crate) async fn mirror_person(
    tx: &mut Tx,
    dir: &dyn DirectoryWrites,
    id: Uuid,
) -> Result<bool, Failure> {
    share(tx, "person", id).await?;
    let Some(snap) = snapshot::people(tx, Select::One(id)).await?.pop() else {
        return Ok(false);
    };
    person_snapshot(tx, dir, snap).await
}

/// Writes one snapshot of a person (shared with the back-fill). A person in the CRM's trash goes
/// through [`DirectoryWrites::trash_person`]: the CRM retracts its facet and the Directory keeps
/// the person active when another plugin asserts it (the answer is true then), or trashes it.
pub(crate) async fn person_snapshot(
    tx: &mut Tx,
    dir: &dyn DirectoryWrites,
    snap: snapshot::PersonSnapshot,
) -> Result<bool, Failure> {
    let id = snap.upsert.id;
    if snap.upsert.status == PersonStatus::Trashed {
        let kept = dir.trash_person(erased(tx), &snap.upsert).await? == TrashOutcome::Kept;
        if !kept {
            dir.sync_identifiers(erased(tx), id, IdentifierKind::Email, &snap.emails)
                .await?;
            dir.sync_relations(erased(tx), id, RelationKind::WorksAt, &snap.works_at)
                .await?;
        }
        return Ok(kept);
    }
    let mut chain = Vec::new();
    let mut next = snap.upsert.merged_into;
    for _ in 0..CHAIN {
        let Some(parent) = next else { break };
        let Some(row) = snapshot::person_rows(tx, Select::One(parent)).await?.pop() else {
            break;
        };
        next = row.merged_into;
        chain.push(row);
    }
    for row in chain.iter().rev() {
        dir.upsert_person(erased(tx), row).await?;
    }
    dir.upsert_person(erased(tx), &snap.upsert).await?;
    dir.sync_identifiers(erased(tx), id, IdentifierKind::Email, &snap.emails)
        .await?;
    dir.sync_relations(erased(tx), id, RelationKind::WorksAt, &snap.works_at)
        .await?;
    // An erased person (also one the previous release erased, which did not dual-write) keeps
    // no identifier, closed history included, and no readable merge snapshot.
    if snap.upsert.status == PersonStatus::Erased {
        dir.mark_erased(erased(tx), id).await?;
    }
    Ok(false)
}

/// Mirrors a company: the row, the domains and the account links (`billed_as`).
pub(crate) async fn mirror_company(
    tx: &mut Tx,
    dir: &dyn DirectoryWrites,
    id: Uuid,
) -> Result<(), Failure> {
    share(tx, "company", id).await?;
    let Some(snap) = snapshot::companies(tx, Select::One(id)).await?.pop() else {
        return Ok(());
    };
    company_snapshot(tx, dir, snap).await
}

/// Writes a company's own row. One in the CRM's trash goes through
/// [`DirectoryWrites::trash_organization`]: the answer is true when another plugin still asserts
/// it, so the CRM's part is gone from the Directory and the organization stays.
async fn organization_row(
    tx: &mut Tx,
    dir: &dyn DirectoryWrites,
    row: &OrganizationUpsert,
) -> Result<bool, Failure> {
    if row.status == OrganizationStatus::Trashed {
        return Ok(dir.trash_organization(erased(tx), row).await? == TrashOutcome::Kept);
    }
    dir.upsert_organization(erased(tx), row).await?;
    Ok(false)
}

/// The company came back from the CRM's trash, where the Directory may have kept it for another
/// plugin without the CRM's part: everything the CRM says about it is written again, the contacts
/// who work there included.
pub(crate) async fn mirror_restored_company(
    tx: &mut Tx,
    dir: &dyn DirectoryWrites,
    id: Uuid,
) -> Result<(), Failure> {
    mirror_company(tx, dir, id).await?;
    let contacts: Vec<Uuid> = sqlx::query_scalar(
        "SELECT person_id FROM crm.affiliation WHERE company_id = $1 AND is_current \
         ORDER BY person_id",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await?;
    for person in contacts {
        mirror_person(tx, dir, person).await?;
    }
    Ok(())
}

/// Writes one snapshot of a company (shared with the back-fill).
pub(crate) async fn company_snapshot(
    tx: &mut Tx,
    dir: &dyn DirectoryWrites,
    snap: snapshot::CompanySnapshot,
) -> Result<(), Failure> {
    organization_chain(tx, dir, snap.upsert.merged_into).await?;
    let id = snap.upsert.id;
    if organization_row(tx, dir, &snap.upsert).await? {
        return Ok(());
    }
    dir.sync_identifiers(erased(tx), id, IdentifierKind::Domain, &snap.domains)
        .await?;
    let mut billed = Vec::new();
    let mut unlinked = Vec::new();
    for link in &snap.accounts {
        let account = dir.upsert_account(erased(tx), &link.account).await?;
        let relation = AssertRelation {
            project_id: snap.upsert.project_id,
            kind: RelationKind::BilledAs,
            from_id: id,
            to_id: account,
            method: link.method,
            confidence: None,
            evidence: Value::Object(serde_json::Map::new()),
            data_class: snap.upsert.standard.data_class.clone(),
            valid_from: Some(link.since),
        };
        if link.linked {
            billed.push(relation);
        } else {
            unlinked.push((relation, link.changed));
        }
    }
    dir.sync_relations(erased(tx), id, RelationKind::BilledAs, &billed)
        .await?;
    // A link the CRM unlinked before the Directory heard of it leaves a closed relation, so the
    // Analytics export names the account as removed (a later unlink closes its own).
    for (relation, ended) in &unlinked {
        dir.record_closed_relation(erased(tx), relation, *ended)
            .await?;
    }
    if snap.upsert.status == OrganizationStatus::Erased {
        dir.mark_erased(erased(tx), id).await?;
    }
    Ok(())
}

/// Mirrors only the company's own row (a change that touches no domain or link: a delete, the
/// version bump of a contact change, a tombstone repointed by a later merge). Returns whether the
/// company was deleted in the CRM while another plugin still asserts it in the Directory: its
/// graph entity stays active then.
pub(crate) async fn mirror_company_row(
    tx: &mut Tx,
    dir: &dyn DirectoryWrites,
    id: Uuid,
) -> Result<bool, Failure> {
    share(tx, "company", id).await?;
    let Some(row) = snapshot::company_rows(tx, Select::One(id)).await?.pop() else {
        return Ok(false);
    };
    organization_chain(tx, dir, row.merged_into).await?;
    organization_row(tx, dir, &row).await
}

/// Writes the survivors of a merged company, oldest ancestor first.
async fn organization_chain(
    tx: &mut Tx,
    dir: &dyn DirectoryWrites,
    first: Option<Uuid>,
) -> Result<(), Failure> {
    let mut chain = Vec::new();
    let mut next = first;
    for _ in 0..CHAIN {
        let Some(parent) = next else { break };
        let Some(row) = snapshot::company_rows(tx, Select::One(parent)).await?.pop() else {
            break;
        };
        next = row.merged_into;
        chain.push(row);
    }
    for row in chain.iter().rev() {
        organization_row(tx, dir, row).await?;
    }
    Ok(())
}

/// Mirrors a product account (a health-only change leaves the row equal and writes nothing).
pub(crate) async fn mirror_account(
    tx: &mut Tx,
    dir: &dyn DirectoryWrites,
    namespace: &str,
    account_id: &str,
) -> Result<(), Failure> {
    sqlx::query(
        "SELECT 1 FROM crm.product_account WHERE namespace = $1 AND account_id = $2 \
         FOR KEY SHARE",
    )
    .bind(namespace)
    .bind(account_id)
    .fetch_optional(&mut **tx)
    .await?;
    let rows = snapshot::accounts(
        tx,
        AccountSelect::One {
            namespace: namespace.to_owned(),
            account_id: account_id.to_owned(),
        },
    )
    .await?;
    for row in rows {
        dir.upsert_account(erased(tx), &row).await?;
    }
    Ok(())
}

/// The end of the merge's 90 days (the CRM's retention of its own record, and the Directory's).
fn window_end(at: Timestamp) -> Result<Timestamp, Failure> {
    at.as_jiff()
        .checked_add(SignedDuration::from_hours(24 * MERGE_RECORD_DAYS))
        .map(Timestamp::from_jiff)
        .map_err(|_| unavailable("merge window").into())
}

/// Keeps of one snapshot side only what the Directory itself holds about the entity: its base
/// fields, its status and its identifiers. A company's contacts (affiliation rows, titles), field
/// sources, deals and a person's other CRM facets stay in the CRM's own record.
fn side(value: &Value) -> Value {
    fn pick(from: &Value, keys: &[&str]) -> Value {
        let mut out = serde_json::Map::new();
        for key in keys {
            if let Some(v) = from.get(*key) {
                out.insert((*key).to_owned(), v.clone());
            }
        }
        Value::Object(out)
    }
    fn rows(from: &Value, key: &str, keys: &[&str]) -> Value {
        Value::Array(
            from.get(key)
                .and_then(Value::as_array)
                .map(|a| a.iter().map(|r| pick(r, keys)).collect())
                .unwrap_or_default(),
        )
    }
    let mut out = serde_json::Map::new();
    if let Some(person) = value.get("person") {
        out.insert(
            "person".to_owned(),
            pick(
                person,
                &[
                    "id",
                    "number",
                    "project_id",
                    "full_name",
                    "status",
                    "merged_into_id",
                ],
            ),
        );
        out.insert(
            "emails".to_owned(),
            rows(value, "emails", &["email", "match_key", "is_primary"]),
        );
    }
    if let Some(company) = value.get("company") {
        out.insert(
            "company".to_owned(),
            pick(
                company,
                &[
                    "id",
                    "number",
                    "project_id",
                    "name",
                    "website",
                    "status",
                    "merged_into_id",
                ],
            ),
        );
        out.insert(
            "domains".to_owned(),
            rows(value, "domains", &["domain", "is_primary"]),
        );
    }
    Value::Object(out)
}

/// The Directory's merge snapshot: both endpoints as the Directory holds them.
fn directory_snapshot(crm: &Value) -> Value {
    let mut out = serde_json::Map::new();
    for key in ["from", "into"] {
        if let Some(v) = crm.get(key) {
            out.insert(key.to_owned(), side(v));
        }
    }
    Value::Object(out)
}

/// What moved, as counts (the CRM's lists name the ids of its own contacts and rows).
fn moved_counts(moved: &Value) -> Value {
    let mut out = serde_json::Map::new();
    if let Some(map) = moved.as_object() {
        for (key, v) in map {
            // The CRM's own undo data stays in the CRM's record (the Directory's `format` says what
            // its own record can undo).
            if key == "format" {
                continue;
            }
            match v {
                Value::Array(a) => {
                    out.insert(key.clone(), Value::from(a.len()));
                }
                Value::Number(_) => {
                    out.insert(key.clone(), v.clone());
                }
                _ => {}
            }
        }
    }
    Value::Object(out)
}

/// Mirrors the merge record `record` (the CRM's own table row) before the Directory's
/// merges exist.
pub(crate) async fn mirror_merge_record(
    tx: &mut Tx,
    dir: &dyn DirectoryWrites,
    record: Uuid,
) -> Result<(), Failure> {
    let row = sqlx::query(
        "SELECT entity, from_id, into_id, snapshot, moved, choices, actor, at FROM crm.merge_record \
         WHERE id = $1",
    )
    .bind(record)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else { return Ok(()) };
    let entity: String = row.try_get("entity")?;
    let from_id: Uuid = row.try_get("from_id")?;
    let (kind, project): (EntityKind, Uuid) = if entity == "person" {
        let project = snapshot::person_rows(tx, Select::One(from_id))
            .await?
            .pop()
            .map(|p| p.project_id);
        (
            EntityKind::Person,
            project.ok_or_else(|| unavailable("merge"))?,
        )
    } else {
        let project = snapshot::company_rows(tx, Select::One(from_id))
            .await?
            .pop()
            .map(|p| p.project_id);
        (
            EntityKind::Organization,
            project.ok_or_else(|| unavailable("merge"))?,
        )
    };
    let at: Timestamp = row.try_get("at")?;
    let merge = MergeMirror {
        id: record,
        project_id: project,
        entity: kind,
        from_id,
        from_ref: None,
        into_id: row.try_get("into_id")?,
        into_ref: None,
        snapshot: directory_snapshot(&row.try_get::<Value, _>("snapshot")?),
        moved: moved_counts(&row.try_get::<Value, _>("moved")?),
        choices: Value::Object(serde_json::Map::new()),
        actor: row.try_get("actor")?,
        at,
        // The window runs from the merge itself, never from the copy (a back-fill is later).
        undo_until: Some(window_end(at)?),
        undone_at: None,
    };
    dir.mirror_merge(erased(tx), &merge).await?;
    Ok(())
}

/// Mirrors only the person's own row (a tombstone repointed by a later merge, or the row the
/// Directory needs before it merges).
pub(crate) async fn mirror_person_row(
    tx: &mut Tx,
    dir: &dyn DirectoryWrites,
    id: Uuid,
) -> Result<(), Failure> {
    share(tx, "person", id).await?;
    let Some(row) = snapshot::person_rows(tx, Select::One(id)).await?.pop() else {
        return Ok(());
    };
    let mut chain = Vec::new();
    let mut next = row.merged_into;
    for _ in 0..CHAIN {
        let Some(parent) = next else { break };
        let Some(p) = snapshot::person_rows(tx, Select::One(parent)).await?.pop() else {
            break;
        };
        next = p.merged_into;
        chain.push(p);
    }
    for p in chain.iter().rev() {
        dir.upsert_person(erased(tx), p).await?;
    }
    dir.upsert_person(erased(tx), &row).await?;
    Ok(())
}

/// Runs a merge of two people or two organizations in the Directory, from the CRM's transaction
/// (DR5b): the Directory merges the `P`/`C` graph rows, moves its identifiers and relations,
/// writes its merge record under the CRM's record id and emits `directory.*.merged`.
pub(crate) async fn directory_merge(
    tx: &mut Tx,
    dir: &dyn DirectoryWrites,
    kind: EntityKind,
    loser: Uuid,
    survivor: Uuid,
    record: Uuid,
    choices: Value,
) -> Result<(), Failure> {
    let merge = MergeEntities {
        kind,
        loser,
        survivor,
        merge_record: record,
        choices,
    };
    dir.merge(erased(tx), &merge).await?;
    Ok(())
}

/// A person merge, after the CRM's own writes and the Directory's merge: the loser (so its row is
/// the tombstone the CRM holds), the survivor and the earlier tombstones that now point at it.
pub(crate) async fn mirror_person_after_merge(
    tx: &mut Tx,
    dir: &dyn DirectoryWrites,
    loser: Uuid,
    survivor: Uuid,
    earlier: &[Uuid],
) -> Result<(), Failure> {
    mirror_person(tx, dir, loser).await?;
    mirror_person(tx, dir, survivor).await?;
    for id in earlier {
        mirror_person(tx, dir, *id).await?;
    }
    Ok(())
}

/// A company merge, after the CRM's own writes and the Directory's merge: the loser, the
/// survivor, the earlier tombstones, and the people whose affiliations moved.
pub(crate) async fn mirror_company_after_merge(
    tx: &mut Tx,
    dir: &dyn DirectoryWrites,
    loser: Uuid,
    survivor: Uuid,
    earlier: &[Uuid],
    people: &[Uuid],
) -> Result<(), Failure> {
    mirror_company(tx, dir, loser).await?;
    mirror_company(tx, dir, survivor).await?;
    for id in earlier {
        mirror_company_row(tx, dir, *id).await?;
    }
    for id in people {
        mirror_person(tx, dir, *id).await?;
    }
    Ok(())
}

/// Erasure: the person's row and emptied sets, then the Directory's own erase (values and
/// identifiers dropped, merge snapshots redacted). A fenced Directory still erases: `Fenced`
/// (like every Directory error that leaves the transaction usable) from the mirror write is
/// skipped, because `mark_erased` is exempt from the fence.
///
/// Any other error stops the erasure and is returned: a failed statement leaves the transaction
/// aborted, so `mark_erased` could only fail on it, and the caller must see the real cause. A
/// transient one makes `in_tx_exempt` run the whole erasure again; the others roll everything
/// back and the privacy job retries it. Before the mirror, `mirror_person` can only produce a
/// `Failure::Error` for a stored status or visibility it cannot read, which is data damage and
/// not a Directory fence, so that one is returned too.
pub(crate) async fn mirror_erased(
    tx: &mut Tx,
    dir: &dyn DirectoryWrites,
    id: Uuid,
) -> Result<(), Failure> {
    match mirror_person(tx, dir, id).await {
        Ok(_) => {}
        Err(Failure::Directory(e)) if !e.aborts_transaction() => {}
        Err(other) => return Err(other),
    }
    dir.mark_erased(erased(tx), id).await?;
    Ok(())
}

/// Hard deletes: the Directory drops its rows for these entities once the CRM has.
pub(crate) async fn purge_entities(
    tx: &mut Tx,
    dir: &dyn DirectoryWrites,
    ids: &[Uuid],
) -> Result<(), Failure> {
    for id in ids {
        dir.purge_entity(erased(tx), *id).await?;
    }
    Ok(())
}

/// Which of `ids` the Directory still holds (other plugins' assertions keep an entity alive).
pub(crate) async fn present(
    tx: &mut Tx,
    dir: &dyn DirectoryWrites,
    ids: &[Uuid],
) -> Result<Vec<Uuid>, Failure> {
    Ok(dir.present_entities(erased(tx), ids).await?)
}

/// One merge record for the back-fill: skipped when either end is gone from the CRM, and the
/// ends that were erased are erased in the Directory too (the record's snapshot is redacted).
pub(crate) async fn mirror_merge_of(
    tx: &mut Tx,
    dir: &dyn DirectoryWrites,
    record: Uuid,
    now: Timestamp,
) -> Result<(), Failure> {
    let Some(row) =
        sqlx::query("SELECT entity, from_id, into_id, at FROM crm.merge_record WHERE id = $1")
            .bind(record)
            .fetch_optional(&mut **tx)
            .await?
    else {
        return Ok(());
    };
    // Past its 90 days the record is not copied: the sweep would delete it at once.
    if window_end(row.try_get("at")?)? <= now {
        return Ok(());
    }
    let entity: String = row.try_get("entity")?;
    let ends = [
        row.try_get::<Uuid, _>("from_id")?,
        row.try_get::<Uuid, _>("into_id")?,
    ];
    let table = if entity == "person" {
        "person"
    } else {
        "company"
    };
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT id, status FROM crm.{table} WHERE id = ANY($1)"
    )))
    .bind(ends.as_slice())
    .fetch_all(&mut **tx)
    .await?;
    if rows.len() < 2 {
        return Ok(());
    }
    mirror_merge_record(tx, dir, record).await?;
    for r in rows {
        if r.try_get::<String, _>("status")? == "erased" {
            dir.mark_erased(erased(tx), r.try_get("id")?).await?;
        }
    }
    Ok(())
}
