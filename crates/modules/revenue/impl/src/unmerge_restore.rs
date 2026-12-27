//! The restore of a merge's moved rows (ADR-0126 section 8, OD4 a, DR5c part 2).
//!
//! For every `revenue.merge_move` row of the merge record that no undo has looked at, the row goes
//! back to its state before the merge, only while it still equals the state the merge left (the
//! `after` image); what is not restored is recorded, never a value:
//!
//! * `restored`: the row is back to what it was before the merge;
//! * `kept_changed`: the row holds another state now (an edit, a later merge, a newer link);
//! * `kept_deleted`: the row is gone, or the customer has no current link any more;
//! * `kept_conflict`: restoring it would collide with a row that exists now.
//!
//! A re-pointed customer link is closed and the loser's link opened again the way
//! [`replace_link`] does the merge's (history kept, `created_via = crm_unmerge`, the pre-merge
//! account side, method and confidence read from the closed row; `revenue.customer.mapped`, a
//! newer revision and a dictionary push follow). Rows are taken latest first (`at` descending), so
//! chained merges unwind in order. A row marked `undone_at` is never looked at again.

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_revenue_api::RevenueError;

use crate::RevenueDeps;
use crate::links::{
    CurrentLink, LinkSource, Provenance, current_link, lock_customer, replace_link,
};
use crate::service::unavailable;
use crate::unmerged::{DirectoryUnmerge, lock_merge};

/// One log row.
struct Logged {
    table: String,
    row_id: String,
    source_id: Option<Uuid>,
    customer: Option<String>,
    action: String,
    before: Value,
    after: Option<Value>,
}

async fn mark(tx: &mut Tx, record: Uuid, l: &Logged, outcome: &str) -> Result<(), RevenueError> {
    sqlx::query(
        "UPDATE revenue.merge_move SET undone_at = now(), undo_outcome = $4
         WHERE merge_record_id = $1 AND table_name = $2 AND row_id = $3 AND undone_at IS NULL",
    )
    .bind(record)
    .bind(&l.table)
    .bind(&l.row_id)
    .bind(outcome)
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok(())
}

fn id_of(v: &Value, key: &str) -> Option<Uuid> {
    v.get(key)?.as_str()?.parse().ok()
}

fn text_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)?.as_str()
}

/// Puts back what the merge moved; whether any row of the log was looked at.
pub(crate) async fn apply(
    deps: &RevenueDeps,
    tx: &mut Tx,
    undone: DirectoryUnmerge,
) -> Result<bool, RevenueError> {
    let record = undone.record;
    // A merge's re-point and its undo never run at the same time.
    lock_merge(tx, record).await.map_err(unavailable)?;
    let rows = sqlx::query(
        "SELECT table_name, row_id, source_id, stripe_customer_id, action, before, after
         FROM revenue.merge_move WHERE merge_record_id = $1 AND undone_at IS NULL
         ORDER BY at DESC, table_name, row_id FOR UPDATE",
    )
    .bind(record)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    if rows.is_empty() {
        return Ok(false);
    }
    let cx = Ctx::system("revenue.directory_unmerged", deps.clock.clone());
    for row in &rows {
        let l = Logged {
            table: row.try_get("table_name").map_err(unavailable)?,
            row_id: row.try_get("row_id").map_err(unavailable)?,
            source_id: row.try_get("source_id").map_err(unavailable)?,
            customer: row.try_get("stripe_customer_id").map_err(unavailable)?,
            action: row.try_get("action").map_err(unavailable)?,
            before: row.try_get("before").map_err(unavailable)?,
            after: row.try_get("after").map_err(unavailable)?,
        };
        let outcome = match l.table.as_str() {
            "customer_link" => Box::pin(restore_link(deps, tx, record, &l)).await?,
            "account_company" => restore_account(deps, tx, &l).await?,
            "link_suggestion" if l.action == "deleted" => {
                Box::pin(reinsert_suggestion(deps, tx, &cx, &l)).await?
            }
            "link_suggestion" => Box::pin(restore_suggestion(deps, tx, &cx, &l)).await?,
            _ => "kept_changed",
        };
        mark(tx, record, &l, outcome).await?;
    }
    Ok(true)
}

/// The display name of a company for a restored candidate (the log keeps no names): the
/// directory's, or the key.
async fn company_name(deps: &RevenueDeps, cx: &Ctx, key: &str) -> String {
    match deps.crm.by_key(cx, key).await {
        Ok(Some(info)) if !info.name.is_empty() => info.name,
        _ => key.to_owned(),
    }
}

/// Whether the open link `current` is the link the merge opened (`logged`), or the restoration of
/// exactly that link: a later merge's undo closes the logged link and opens a fresh one that
/// carries `restored_from = <the closed link>` in its evidence, so an earlier merge's undo
/// recognises it as its own link in the same state. A link opened any other way (a manual
/// relink, a re-derivation) names no such lineage and is kept.
async fn is_merge_link(
    tx: &mut Tx,
    current: Uuid,
    logged: Option<Uuid>,
) -> Result<bool, RevenueError> {
    let Some(logged) = logged else {
        return Ok(false);
    };
    if current == logged {
        return Ok(true);
    }
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM revenue.customer_link
         WHERE id = $1 AND created_via = 'crm_unmerge' AND evidence->>'restored_from' = $2)",
    )
    .bind(current)
    .bind(logged.to_string())
    .fetch_one(&mut **tx)
    .await
    .map_err(unavailable)
}

/// The merge closed the customer's link and opened a new one for the survivor (`after.link_id`):
/// while that row (or its restoration, see [`is_merge_link`]) is still the open link and names the survivor, it is closed and the loser's
/// link, as it was, is opened again.
async fn restore_link(
    deps: &RevenueDeps,
    tx: &mut Tx,
    record: Uuid,
    l: &Logged,
) -> Result<&'static str, RevenueError> {
    let (Some(source_id), Some(customer), Some(after)) =
        (l.source_id, l.customer.as_deref(), l.after.as_ref())
    else {
        return Ok("kept_conflict");
    };
    let Ok(old_id) = l.row_id.parse::<Uuid>() else {
        return Ok("kept_conflict");
    };
    lock_customer(tx, source_id, customer).await?;
    let Some(cur) = current_link(tx, source_id, customer, true).await? else {
        return Ok("kept_deleted");
    };
    let at_merge = is_merge_link(tx, cur.id, id_of(after, "link_id")).await?
        && cur.sides().company.as_ref().map(|c| c.id) == id_of(after, "company_id");
    if !at_merge {
        return Ok("kept_changed");
    }
    // The row the merge closed holds the account side, the method and the confidence.
    let old: Option<CurrentLink> = sqlx::query_as(
        "SELECT id, account_ref, account_method, account_confidence::float8 AS account_confidence,
                company_id, company_key, company_method, company_confidence::float8 AS company_confidence
         FROM revenue.customer_link WHERE id = $1",
    )
    .bind(old_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    let Some(old) = old else {
        return Ok("kept_conflict");
    };
    let sides = old.sides();
    if sides.company.as_ref().map(|c| c.id) != id_of(&l.before, "company_id") {
        return Ok("kept_conflict");
    }
    let source: Option<(String, String)> =
        sqlx::query_as("SELECT key, warehouse_id FROM revenue.source WHERE id = $1")
            .bind(source_id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(unavailable)?;
    let Some((key, warehouse_id)) = source else {
        return Ok("kept_deleted");
    };
    let source = LinkSource {
        id: source_id,
        key,
        warehouse_id,
    };
    replace_link(
        deps,
        tx,
        &source,
        customer,
        &sides,
        &Provenance {
            created_by: None,
            via: "crm_unmerge",
            evidence: json!({"mergerecord": record, "restored_from": old_id}),
        },
    )
    .await?;
    Ok("restored")
}

/// The account's company, while it is still the survivor the merge wrote.
async fn restore_account(
    deps: &RevenueDeps,
    tx: &mut Tx,
    l: &Logged,
) -> Result<&'static str, RevenueError> {
    let Some(after) = l.after.as_ref() else {
        return Ok("kept_conflict");
    };
    let row = sqlx::query(
        "SELECT company_id, company_key FROM revenue.account_company
         WHERE account_ref = $1 FOR UPDATE",
    )
    .bind(&l.row_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    let Some(row) = row else {
        return Ok("kept_deleted");
    };
    let id: Uuid = row.try_get("company_id").map_err(unavailable)?;
    let key: String = row.try_get("company_key").map_err(unavailable)?;
    if Some(id) != id_of(after, "company_id") || Some(key.as_str()) != text_of(after, "company_key")
    {
        return Ok("kept_changed");
    }
    let (Some(back_id), Some(back_key)) = (
        id_of(&l.before, "company_id"),
        text_of(&l.before, "company_key"),
    ) else {
        return Ok("kept_conflict");
    };
    sqlx::query(
        "UPDATE revenue.account_company SET company_id = $2, company_key = $3, updated_at = $4
         WHERE account_ref = $1",
    )
    .bind(&l.row_id)
    .bind(back_id)
    .bind(back_key)
    .bind(deps.clock.now())
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok("restored")
}

/// A candidate the merge re-pointed to the survivor, while it is still that open candidate.
async fn restore_suggestion(
    deps: &RevenueDeps,
    tx: &mut Tx,
    cx: &Ctx,
    l: &Logged,
) -> Result<&'static str, RevenueError> {
    let (Some(after), Ok(id)) = (l.after.as_ref(), l.row_id.parse::<Uuid>()) else {
        return Ok("kept_conflict");
    };
    let row = sqlx::query(
        "SELECT source_id, stripe_customer_id, company_id, company_key, status
         FROM revenue.link_suggestion WHERE id = $1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    let Some(row) = row else {
        return Ok("kept_deleted");
    };
    let source_id: Uuid = row.try_get("source_id").map_err(unavailable)?;
    let customer: String = row.try_get("stripe_customer_id").map_err(unavailable)?;
    let company: Option<Uuid> = row.try_get("company_id").map_err(unavailable)?;
    let key: Option<String> = row.try_get("company_key").map_err(unavailable)?;
    let status: String = row.try_get("status").map_err(unavailable)?;
    if company != id_of(after, "company_id")
        || key.as_deref() != text_of(after, "company_key")
        || status != "open"
    {
        return Ok("kept_changed");
    }
    let (Some(back_id), Some(back_key)) = (
        id_of(&l.before, "company_id"),
        text_of(&l.before, "company_key"),
    ) else {
        return Ok("kept_conflict");
    };
    let taken: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM revenue.link_suggestion
         WHERE source_id = $1 AND stripe_customer_id = $2 AND company_id = $3)",
    )
    .bind(source_id)
    .bind(&customer)
    .bind(back_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(unavailable)?;
    if taken {
        return Ok("kept_conflict");
    }
    let name = company_name(deps, cx, back_key).await;
    sqlx::query(
        "UPDATE revenue.link_suggestion SET company_id = $2, company_key = $3, company_name = $4
         WHERE id = $1",
    )
    .bind(id)
    .bind(back_id)
    .bind(back_key)
    .bind(name)
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok("restored")
}

/// A candidate the merge dropped (the customer already had one for the survivor): inserted again
/// from the logged row, unless one for the loser exists now.
async fn reinsert_suggestion(
    deps: &RevenueDeps,
    tx: &mut Tx,
    cx: &Ctx,
    l: &Logged,
) -> Result<&'static str, RevenueError> {
    let (Ok(id), Some(source_id), Some(customer)) =
        (l.row_id.parse::<Uuid>(), l.source_id, l.customer.as_deref())
    else {
        return Ok("kept_conflict");
    };
    let b = &l.before;
    let (Some(company), Some(key)) = (id_of(b, "company_id"), text_of(b, "company_key")) else {
        return Ok("kept_conflict");
    };
    let created: Option<wrapt_core::Timestamp> = b
        .get("created_at")
        .and_then(|v| serde_json::from_value(v.clone()).ok());
    let name = company_name(deps, cx, key).await;
    let inserted = sqlx::query(
        "INSERT INTO revenue.link_suggestion
           (id, source_id, stripe_customer_id, company_id, company_key, company_name, reason,
            score, status, created_at)
         SELECT $1, $2, $3, $4, $5, $6, $7, $8::float8::numeric, $9, COALESCE($10, now())
         WHERE EXISTS (SELECT 1 FROM revenue.source WHERE id = $2)
         ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .bind(source_id)
    .bind(customer)
    .bind(company)
    .bind(key)
    .bind(name)
    .bind(text_of(b, "reason").unwrap_or("name_match"))
    .bind(b.get("score").and_then(Value::as_f64))
    .bind(text_of(b, "status").unwrap_or("open"))
    .bind(created)
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?
    .rows_affected();
    Ok(if inserted == 1 {
        "restored"
    } else {
        "kept_conflict"
    })
}
