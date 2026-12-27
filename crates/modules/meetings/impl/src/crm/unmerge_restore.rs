//! The restore of the rows a merge moved (ADR-0126 section 8, OD4 a, DR5c part 2). It reverses only
//! what the merge changed: a row goes back to its before-image only while it still equals the
//! post-merge image the log recorded; a row edited, moved or deleted since stays as it is and is
//! recorded as kept (`kept_changed`, `kept_deleted`, `kept_conflict`). Per meeting the order is the
//! merge's reverse: completed company ids, folds (the survivor row back to its image before the
//! fold, then the folded row re-inserted), re-pointed company links, re-pointed participants. Folds
//! unwind one by one: the one whose post-merge image the survivor row still equals goes first, so
//! two folds into one row undo latest first, and an earlier one undone first finds the row changed
//! and is kept. `coalesced` rows are keyed `"<survivor ref>+<loser ref>"` or, when written by the
//! previous release, by the survivor ref alone; both forms are read. The meeting is announced as the
//! merge announced it.

use std::collections::{BTreeMap, HashMap};

use serde::Deserialize;
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::refs::Ref;
use wrapt_db::Tx;

use super::unmerged::{DirectoryUnmerge, lock_merge};
use crate::deps::MeetingsDeps;
use crate::failure::Failure;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Restored,
    Changed,
    Deleted,
    Conflict,
}

impl Outcome {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Restored => "restored",
            Self::Changed => "kept_changed",
            Self::Deleted => "kept_deleted",
            Self::Conflict => "kept_conflict",
        }
    }
}

struct Logged {
    table: String,
    row_id: String,
    action: String,
    before: Value,
    after: Option<Value>,
}

/// A fold's image of a company link.
#[derive(Debug, Clone, PartialEq, Deserialize)]
struct Image {
    company_id: Option<Uuid>,
    relationship: Option<String>,
    is_primary: bool,
    participants: i32,
}

/// The whole row a fold deleted.
#[derive(Deserialize)]
struct Whole {
    company_ref: String,
    #[serde(flatten)]
    image: Image,
}

#[derive(Deserialize)]
struct Pointer {
    company_ref: String,
    company_id: Option<Uuid>,
}

#[derive(Deserialize)]
struct PersonPointer {
    person_ref: String,
}

fn parse<T: for<'de> Deserialize<'de>>(v: &Value) -> Option<T> {
    serde_json::from_value(v.clone()).ok()
}

/// Restores the rows of one undone merge; whether it looked at any row not yet handled.
pub(super) async fn apply(
    deps: &MeetingsDeps,
    cx: &Ctx,
    tx: &mut Tx,
    undone: DirectoryUnmerge,
) -> Result<bool, Failure> {
    // The merge's pages and this undo never overlap.
    lock_merge(tx, undone.record).await?;
    let rows = sqlx::query(
        "SELECT meeting_id, table_name, row_id, action, before, after FROM meetings.merge_move \
         WHERE merge_record_id = $1 AND undone_at IS NULL \
         ORDER BY at DESC, meeting_id, table_name, row_id",
    )
    .bind(undone.record)
    .fetch_all(&mut **tx)
    .await?;
    if rows.is_empty() {
        return Ok(false);
    }
    let mut by_meeting: BTreeMap<Uuid, Vec<Logged>> = BTreeMap::new();
    for row in &rows {
        by_meeting
            .entry(row.try_get("meeting_id")?)
            .or_default()
            .push(Logged {
                table: row.try_get("table_name")?,
                row_id: row.try_get("row_id")?,
                action: row.try_get("action")?,
                before: row.try_get("before")?,
                after: row.try_get("after")?,
            });
    }
    for (meeting, logs) in by_meeting {
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM meetings.meeting WHERE id = $1)")
                .bind(meeting)
                .fetch_one(&mut **tx)
                .await?;
        let outcomes = if exists {
            restore_meeting(deps, cx, tx, meeting, &logs).await?
        } else {
            vec![Outcome::Deleted; logs.len()]
        };
        for (log, outcome) in logs.iter().zip(&outcomes) {
            sqlx::query(
                "UPDATE meetings.merge_move SET undone_at = $5, undo_outcome = $6 \
                 WHERE merge_record_id = $1 AND table_name = $2 AND meeting_id = $3 \
                   AND row_id = $4",
            )
            .bind(undone.record)
            .bind(&log.table)
            .bind(meeting)
            .bind(&log.row_id)
            .bind(cx.now())
            .bind(outcome.as_str())
            .execute(&mut **tx)
            .await?;
        }
        if outcomes.contains(&Outcome::Restored) {
            super::merged::announce(deps, cx, tx, meeting).await?;
        }
    }
    Ok(true)
}

async fn link_exists(tx: &mut Tx, meeting: Uuid, company_ref: &str) -> Result<bool, Failure> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM meetings.meeting_company \
         WHERE meeting_id = $1 AND company_ref = $2)",
    )
    .bind(meeting)
    .bind(company_ref)
    .fetch_one(&mut **tx)
    .await?)
}

/// The company's name as the graph has it now (the log holds no names); its key when unknown.
async fn name_of(
    deps: &MeetingsDeps,
    cx: &Ctx,
    tx: &mut Tx,
    company_ref: &str,
    cache: &mut HashMap<String, String>,
) -> Result<String, Failure> {
    if let Some(name) = cache.get(company_ref) {
        return Ok(name.clone());
    }
    let mut name = company_ref.to_owned();
    if let Ok(parsed) = company_ref.parse::<Ref>() {
        let resolution = deps.graph.resolve_one(tx, cx.principal(), &parsed).await?;
        if let Some(title) = resolution.title.filter(|t| !t.is_empty()) {
            name = title;
        }
    }
    cache.insert(company_ref.to_owned(), name.clone());
    Ok(name)
}

#[allow(clippy::too_many_lines)]
async fn restore_meeting(
    deps: &MeetingsDeps,
    cx: &Ctx,
    tx: &mut Tx,
    meeting: Uuid,
    logs: &[Logged],
) -> Result<Vec<Outcome>, Failure> {
    let mut out: Vec<Option<Outcome>> = vec![None; logs.len()];
    let mut names = HashMap::new();
    let of = |table: &str, action: &str| -> Vec<usize> {
        logs.iter()
            .enumerate()
            .filter(|(_, l)| l.table == table && l.action == action)
            .map(|(i, _)| i)
            .collect()
    };

    // Completed company ids first: they were the merge's last step.
    for i in of("meeting_company", "completed") {
        let log = &logs[i];
        let after: Option<Uuid> = log
            .after
            .as_ref()
            .and_then(|a| a.get("company_id"))
            .and_then(|v| serde_json::from_value(v.clone()).ok());
        let done = sqlx::query(
            "UPDATE meetings.meeting_company SET company_id = NULL \
             WHERE meeting_id = $1 AND company_ref = $2 AND company_id IS NOT DISTINCT FROM $3",
        )
        .bind(meeting)
        .bind(&log.row_id)
        .bind(after)
        .execute(&mut **tx)
        .await?
        .rows_affected();
        out[i] = Some(if done == 1 {
            Outcome::Restored
        } else if link_exists(tx, meeting, &log.row_id).await? {
            Outcome::Changed
        } else {
            Outcome::Deleted
        });
    }

    // Folds: the survivor row back to its image before the fold, one fold at a time.
    let folds = of("meeting_company", "coalesced");
    let mut pending = folds.clone();
    loop {
        let mut hit = None;
        for (at, &i) in pending.iter().enumerate() {
            let log = &logs[i];
            let survivor = log
                .row_id
                .split_once('+')
                .map_or(log.row_id.as_str(), |(s, _)| s);
            let (Some(before), Some(after)) = (
                parse::<Image>(&log.before),
                log.after.as_ref().and_then(parse::<Image>),
            ) else {
                continue;
            };
            let current = sqlx::query(
                "SELECT company_id, relationship, is_primary, participants \
                 FROM meetings.meeting_company WHERE meeting_id = $1 AND company_ref = $2 \
                 FOR UPDATE",
            )
            .bind(meeting)
            .bind(survivor)
            .fetch_optional(&mut **tx)
            .await?;
            let Some(current) = current else { continue };
            let now = Image {
                company_id: current.try_get("company_id")?,
                relationship: current.try_get("relationship")?,
                is_primary: current.try_get("is_primary")?,
                participants: current.try_get("participants")?,
            };
            if now != after {
                continue;
            }
            sqlx::query(
                "UPDATE meetings.meeting_company SET company_id = $3, relationship = $4, \
                   is_primary = $5, participants = $6 \
                 WHERE meeting_id = $1 AND company_ref = $2",
            )
            .bind(meeting)
            .bind(survivor)
            .bind(before.company_id)
            .bind(&before.relationship)
            .bind(before.is_primary)
            .bind(before.participants)
            .execute(&mut **tx)
            .await?;
            out[i] = Some(Outcome::Restored);
            hit = Some(at);
            break;
        }
        let Some(at) = hit else { break };
        pending.remove(at);
    }
    for &i in &pending {
        let survivor = logs[i]
            .row_id
            .split_once('+')
            .map_or(logs[i].row_id.as_str(), |(s, _)| s);
        out[i] = Some(if link_exists(tx, meeting, survivor).await? {
            Outcome::Changed
        } else {
            Outcome::Deleted
        });
    }
    // The folded rows follow their fold: back when it is undone, kept with it otherwise.
    for i in of("meeting_company", "deleted") {
        let log = &logs[i];
        let partner = folds
            .iter()
            .copied()
            .find(|&f| {
                logs[f]
                    .row_id
                    .split_once('+')
                    .is_some_and(|(_, l)| l == log.row_id)
            })
            .or_else(|| {
                folds
                    .iter()
                    .copied()
                    .find(|&f| !logs[f].row_id.contains('+'))
            });
        match partner.and_then(|p| out[p]) {
            Some(o) if o != Outcome::Restored => {
                out[i] = Some(o);
                continue;
            }
            _ => {}
        }
        let Some(whole) = parse::<Whole>(&log.before) else {
            out[i] = Some(Outcome::Changed);
            continue;
        };
        let name = name_of(deps, cx, tx, &whole.company_ref, &mut names).await?;
        let inserted = sqlx::query(
            "INSERT INTO meetings.meeting_company (meeting_id, company_ref, company_id, \
               company_name, relationship, is_primary, participants) \
             VALUES ($1, $2, $3, $4, $5, $6, $7) ON CONFLICT (meeting_id, company_ref) DO NOTHING",
        )
        .bind(meeting)
        .bind(&whole.company_ref)
        .bind(whole.image.company_id)
        .bind(&name)
        .bind(&whole.image.relationship)
        .bind(whole.image.is_primary)
        .bind(whole.image.participants)
        .execute(&mut **tx)
        .await?
        .rows_affected();
        out[i] = Some(if inserted == 1 {
            Outcome::Restored
        } else {
            Outcome::Conflict
        });
    }

    // Re-pointed company links.
    for i in of("meeting_company", "repointed") {
        let log = &logs[i];
        let (Some(before), Some(after)) = (
            parse::<Pointer>(&log.before),
            log.after.as_ref().and_then(parse::<Pointer>),
        ) else {
            out[i] = Some(Outcome::Changed);
            continue;
        };
        let current: Option<Option<Uuid>> = sqlx::query_scalar(
            "SELECT company_id FROM meetings.meeting_company \
             WHERE meeting_id = $1 AND company_ref = $2 FOR UPDATE",
        )
        .bind(meeting)
        .bind(&after.company_ref)
        .fetch_optional(&mut **tx)
        .await?;
        out[i] = Some(match current {
            None => Outcome::Deleted,
            Some(id) if id != after.company_id => Outcome::Changed,
            Some(_) if link_exists(tx, meeting, &before.company_ref).await? => Outcome::Conflict,
            Some(_) => {
                let name = name_of(deps, cx, tx, &before.company_ref, &mut names).await?;
                sqlx::query(
                    "UPDATE meetings.meeting_company SET company_ref = $3, company_id = $4, \
                       company_name = $5 WHERE meeting_id = $1 AND company_ref = $2",
                )
                .bind(meeting)
                .bind(&after.company_ref)
                .bind(&before.company_ref)
                .bind(before.company_id)
                .bind(&name)
                .execute(&mut **tx)
                .await?;
                Outcome::Restored
            }
        });
    }

    // Re-pointed participants.
    for i in of("participant", "repointed") {
        let log = &logs[i];
        let (Ok(id), Some(before), Some(after)) = (
            log.row_id.parse::<Uuid>(),
            parse::<PersonPointer>(&log.before),
            log.after.as_ref().and_then(parse::<PersonPointer>),
        ) else {
            out[i] = Some(Outcome::Changed);
            continue;
        };
        let current: Option<Option<String>> = sqlx::query_scalar(
            "SELECT person_ref FROM meetings.participant \
             WHERE id = $1 AND meeting_id = $2 FOR UPDATE",
        )
        .bind(id)
        .bind(meeting)
        .fetch_optional(&mut **tx)
        .await?;
        out[i] = Some(match current {
            None => Outcome::Deleted,
            Some(p) if p.as_deref() != Some(after.person_ref.as_str()) => Outcome::Changed,
            Some(_) => {
                sqlx::query("UPDATE meetings.participant SET person_ref = $2 WHERE id = $1")
                    .bind(id)
                    .bind(&before.person_ref)
                    .execute(&mut **tx)
                    .await?;
                Outcome::Restored
            }
        });
    }

    // Anything this release does not know how to undo stays.
    Ok(out
        .into_iter()
        .map(|o| o.unwrap_or(Outcome::Changed))
        .collect())
}
