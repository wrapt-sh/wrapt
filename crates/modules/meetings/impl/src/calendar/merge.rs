//! Reconciliation by merge (plan D4 "Reconciliation", ADR-0046 "Identity and dedupe"): two live
//! meetings that turn out to be one conference occurrence become one. The older meeting is
//! canonical; the other is merged into it in the same transaction.

use std::collections::HashMap;

use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;

use crate::deps::MeetingsDeps;
use crate::failure::Failure;
use crate::people;

/// Merges `gone` into `keep`: captures with their transcripts, participants (speakers follow),
/// calendar links, action items and decisions with their task refs and states, insight runs,
/// feedback, topics and mentions move to `keep`; chapters (derived from one transcript) are
/// dropped; the graph entity becomes a `merged` tombstone with an alias, so `gone`'s key
/// resolves to `keep`'s. Returns whether `keep`'s primary capture changed.
///
/// # Errors
/// A store or graph failure.
pub(crate) async fn merge_into(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    cx: &Ctx,
    keep: Uuid,
    gone: Uuid,
) -> Result<bool, Failure> {
    // Both rows, in id order (the order every writer of two meetings uses).
    let _locked: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM meetings.meeting WHERE id = ANY($1) ORDER BY id FOR UPDATE",
    )
    .bind(vec![keep, gone])
    .fetch_all(&mut **tx)
    .await?;
    let primary_before: Option<Uuid> =
        sqlx::query_scalar("SELECT primary_capture_id FROM meetings.meeting WHERE id = $1")
            .bind(keep)
            .fetch_one(&mut **tx)
            .await?;
    // Native video recordings follow the survivor first, so its restrictions and purge rules
    // below see them in this transaction (CC1b D3a).
    crate::recordings::repoint_on_merge(tx, gone, keep).await?;
    // The survivor is at least as restrictive as both, before any content moves.
    let owed = reconcile_restrictions(tx, keep, gone).await?;
    // The survivor may be skipped (its own, or the merged meeting's objection carried over) or
    // already purged: the videos that just moved to it follow its rules at once.
    let survivor = crate::meeting::load(tx, keep, false).await?;
    if survivor.purged_at.is_some() {
        crate::recordings::purge_for_meeting(
            deps,
            tx,
            cx,
            keep,
            crate::recordings::PurgeReason::Retention,
        )
        .await?;
    } else if survivor.record_decision == "skip" {
        crate::recordings::purge_for_meeting(
            deps,
            tx,
            cx,
            keep,
            crate::recordings::PurgeReason::MeetingIneligible,
        )
        .await?;
    }

    // Participants: the same address is one person; a transcript speaker follows its person.
    let theirs: Vec<(Uuid, Option<String>, String, String, bool, String)> = sqlx::query_as(
        "SELECT id, email, display_name, role, attended, response FROM meetings.participant WHERE meeting_id = $1",
    )
    .bind(gone)
    .fetch_all(&mut **tx)
    .await?;
    let ours: Vec<(Uuid, Option<String>, String)> = sqlx::query_as(
        "SELECT id, email, display_name FROM meetings.participant WHERE meeting_id = $1",
    )
    .bind(keep)
    .fetch_all(&mut **tx)
    .await?;
    let mut map: HashMap<Uuid, Uuid> = HashMap::new();
    for (id, email, name, role, attended, response) in &theirs {
        let twin = ours.iter().find(|(_, e, n)| match (email, e) {
            (Some(a), Some(b)) => a == b,
            (None, None) => people::normalise_name(n) == people::normalise_name(name),
            _ => false,
        });
        match twin {
            Some((twin_id, _, _)) => {
                sqlx::query(
                    "UPDATE meetings.participant SET \
                       attended = attended OR $2, \
                       role = CASE WHEN role = 'organiser' OR $3 = 'organiser' THEN 'organiser' \
                                   WHEN role = 'invitee' OR $3 = 'invitee' THEN 'invitee' ELSE role END, \
                       response = CASE WHEN response IN ('unknown', 'needs_action') THEN $4 ELSE response END \
                     WHERE id = $1",
                )
                .bind(twin_id)
                .bind(attended)
                .bind(role)
                .bind(response)
                .execute(&mut **tx)
                .await?;
                map.insert(*id, *twin_id);
            }
            None => {
                sqlx::query("UPDATE meetings.participant SET meeting_id = $2 WHERE id = $1")
                    .bind(id)
                    .bind(keep)
                    .execute(&mut **tx)
                    .await?;
            }
        }
    }
    for (from, to) in &map {
        sqlx::query(
            "UPDATE meetings.transcript_speaker SET participant_id = $2 WHERE participant_id = $1",
        )
        .bind(from)
        .bind(to)
        .execute(&mut **tx)
        .await?;
        sqlx::query("DELETE FROM meetings.participant WHERE id = $1")
            .bind(from)
            .execute(&mut **tx)
            .await?;
    }
    // A purged survivor keeps its participants blank (retention plan D6): what moved in from the
    // other meeting carries names and emails, so it is blanked here, in the merge's transaction.
    if survivor.purged_at.is_some() {
        crate::expire::blank_participants(tx, keep).await?;
    }

    for table in [
        "capture",
        "transcript",
        "insight_run",
        "decision",
        "action_item",
        "feedback",
        "calendar_event_link",
    ] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE meetings.{table} SET meeting_id = $2 WHERE meeting_id = $1"
        )))
        .bind(gone)
        .bind(keep)
        .execute(&mut **tx)
        .await?;
    }
    // Derived rows of the other transcript: chapters go; topics and mentions join the survivor's
    // (the graph merge below repoints the `discussed_in` links to match).
    sqlx::query("DELETE FROM meetings.chapter WHERE meeting_id = $1")
        .bind(gone)
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "INSERT INTO meetings.meeting_topic (meeting_id, topic_id, run_id) \
         SELECT $2, topic_id, run_id FROM meetings.meeting_topic WHERE meeting_id = $1 \
         ON CONFLICT DO NOTHING",
    )
    .bind(gone)
    .bind(keep)
    .execute(&mut **tx)
    .await?;
    sqlx::query("DELETE FROM meetings.meeting_topic WHERE meeting_id = $1")
        .bind(gone)
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "INSERT INTO meetings.mention (meeting_id, entity_id, ref, evidence_spans, current, linked, run_id) \
         SELECT $2, entity_id, ref, evidence_spans, current, linked, run_id FROM meetings.mention \
         WHERE meeting_id = $1 ON CONFLICT DO NOTHING",
    )
    .bind(gone)
    .bind(keep)
    .execute(&mut **tx)
    .await?;
    sqlx::query("DELETE FROM meetings.mention WHERE meeting_id = $1")
        .bind(gone)
        .execute(&mut **tx)
        .await?;

    // The folded-away meeting keeps no audience: its shares go before the graph refuses to
    // change it. The survivor's shares stay as they were.
    crate::share::clear_all(deps, tx, cx, gone, false).await?;
    deps.graph.merge(tx, gone, keep).await?;
    sqlx::query(
        "UPDATE meetings.meeting SET merged_into = $2, insights_state = 'none', \
           primary_capture_id = NULL, visibility = 'restricted', acl_principals = '{}', \
           data_class = NULL, version = version + 1, updated_at = $3, \
           crm_fact_version = crm_fact_version + 1 WHERE id = $1",
    )
    .bind(gone)
    .bind(keep)
    .bind(cx.now())
    .execute(&mut **tx)
    .await?;
    // Search forgets the merged meeting.
    crate::events::emit_updated(deps, tx, gone, &["merged"]).await?;

    // The survivor now has both meetings' people: the CRM is asked again, and the merged
    // meeting's feed says cancelled with the bump above.
    crate::crm::rematch(deps, tx, keep).await?;
    let primary_after = crate::meeting::choose_primary(tx, keep).await?;
    // The tasks that moved with the content join a private survivor: they owe a restriction,
    // persisted with the merge.
    let row = crate::meeting::load(tx, keep, false).await?;
    if (owed || row.is_private())
        && row.record_decision != "skip"
        && crate::meeting::has_content(tx, keep).await?
    {
        crate::derived::owe_restriction(deps, tx, cx, keep).await?;
    }
    Ok(primary_before != primary_after)
}

/// Makes `keep` as restrictive as `gone` was: a private meeting makes the survivor private (a
/// manual choice stays manual), and a person's skip or objection carries over (an objection
/// outranks a manual skip). The resolver then evaluates the survivor with these as manual
/// decisions. Returns whether the survivor became private.
async fn reconcile_restrictions(tx: &mut Tx, keep: Uuid, gone: Uuid) -> Result<bool, Failure> {
    let k = crate::meeting::load(tx, keep, false).await?;
    let g = crate::meeting::load(tx, gone, false).await?;
    let mut became_private = false;
    if g.is_private() && !k.is_private() {
        sqlx::query(
            "UPDATE meetings.meeting SET privacy = 'private', privacy_manual = $2 WHERE id = $1",
        )
        .bind(keep)
        .bind(k.privacy_manual || g.privacy_manual)
        .execute(&mut **tx)
        .await?;
        became_private = true;
    } else if g.privacy_manual && g.privacy == "private" && !k.privacy_manual {
        sqlx::query("UPDATE meetings.meeting SET privacy_manual = true WHERE id = $1")
            .bind(keep)
            .execute(&mut **tx)
            .await?;
    }
    let by_person = |reason: Option<&str>| matches!(reason, Some("manual_skip" | "objection"));
    let theirs = g.record_decision == "skip" && by_person(g.decision_reason.as_deref());
    let ours = k.record_decision == "skip" && by_person(k.decision_reason.as_deref());
    let stronger = theirs
        && (!ours
            || (g.decision_reason.as_deref() == Some("objection")
                && k.decision_reason.as_deref() != Some("objection")));
    if stronger {
        sqlx::query(
            "UPDATE meetings.meeting SET record_decision = 'skip', decision_reason = $2, \
               decision_by = $3 WHERE id = $1",
        )
        .bind(keep)
        .bind(&g.decision_reason)
        .bind(g.decision_by)
        .execute(&mut **tx)
        .await?;
    }
    Ok(became_private)
}
