//! The `campaigns.touch` and `campaigns.merged` consumers (CM3a decisions 5 to 9 and 17), driven
//! through the outbox with the real CRM and graph payload types.

use serde_json::json;
use uuid::Uuid;
use wrapt_campaigns_api::{CampaignsError, DismissAnswer, MapAnswer, NewAlias, NewTrackedLink};

use crate::support::{Fx, cmd, member};

const T1: &str = "2026-10-21T10:00:00Z";
const T2: &str = "2026-10-24T10:00:00Z";

fn row(
    person: &str,
    basis: &str,
    models: &[&str],
    retracted: bool,
) -> (String, String, Vec<String>, bool) {
    (
        person.to_owned(),
        basis.to_owned(),
        models.iter().map(|m| (*m).to_owned()).collect(),
        retracted,
    )
}

#[tokio::test]
async fn a_touch_links_the_person_by_slug_without_case_and_a_replay_writes_nothing_more() {
    let fx = Fx::new().await;
    let owner = member(1);
    let c = fx.live(&owner, "Touch one").await;
    fx.keys.person("P-7");
    let shouting = c.slug.to_uppercase();

    fx.touch("P-7", Some((&shouting, T1)), Some((&shouting, T2)), None)
        .await;
    assert_eq!(
        fx.links_of(&c.key).await,
        vec![row("P-7", "touch", &["sourced", "last_non_direct"], false)]
    );
    assert_eq!(fx.event_count("campaigns.lead.linked").await, 1);
    let r = sqlx::query_as::<_, (Option<String>, Option<String>)>(
        "SELECT first_touch_at::text, last_touch_at::text FROM campaigns.lead_link",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert!(r.0.unwrap().starts_with("2026-10-21 10:00:00"));
    assert!(r.1.unwrap().starts_with("2026-10-24 10:00:00"));

    // The same facts again, as a replay of the intake would deliver them.
    fx.touch("P-7", Some((&shouting, T1)), Some((&shouting, T2)), None)
        .await;
    assert_eq!(fx.links_of(&c.key).await.len(), 1);
    assert_eq!(fx.event_count("campaigns.lead.linked").await, 1);
}

#[tokio::test]
async fn first_and_last_touch_of_different_campaigns_credit_each_and_a_draft_is_ignored() {
    let fx = Fx::new().await;
    let owner = member(1);
    let a = fx.live(&owner, "Touch alpha").await;
    let b = fx.live(&owner, "Touch beta").await;
    let draft = fx.draft(&owner, "Touch gamma").await;
    fx.keys.person("P-7");

    fx.touch("P-7", Some((&a.slug, T1)), Some((&b.slug, T2)), None)
        .await;
    assert_eq!(
        fx.links_of(&a.key).await,
        vec![row("P-7", "touch", &["sourced"], false)]
    );
    assert_eq!(
        fx.links_of(&b.key).await,
        vec![row("P-7", "touch", &["last_non_direct"], false)]
    );

    // A later last touch of the first campaign widens its row; a draft never gets one.
    fx.touch("P-7", Some((&a.slug, T1)), Some((&a.slug, T2)), None)
        .await;
    assert_eq!(
        fx.links_of(&a.key).await,
        vec![row("P-7", "touch", &["sourced", "last_non_direct"], false)]
    );
    fx.touch(
        "P-7",
        Some((&draft.slug, T1)),
        Some((&draft.slug, T2)),
        None,
    )
    .await;
    assert!(fx.links_of(&draft.key).await.is_empty());
}

#[tokio::test]
async fn a_retraction_blocks_the_touch_for_good_and_an_erased_person_writes_nothing() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.live(&owner, "Touch blocked").await;
    for k in ["P-7", "P-8", "P-9"] {
        fx.keys.person(k);
    }
    fx.touch("P-7", Some((&c.slug, T1)), None, None).await;
    fx.service
        .retract_lead(
            &cx,
            &c.key,
            cmd(json!({"person_key": "P-7", "basis": "touch", "reason": "Not ours"})),
        )
        .await
        .unwrap();
    let before = fx.event_count("campaigns.lead.linked").await;
    fx.touch("P-7", Some((&c.slug, T1)), Some((&c.slug, T2)), None)
        .await;
    assert_eq!(
        fx.links_of(&c.key).await,
        vec![row("P-7", "touch", &["sourced"], true)]
    );
    assert_eq!(fx.event_count("campaigns.lead.linked").await, before);

    fx.erasure.erase("P-8");
    sqlx::query(
        "INSERT INTO campaigns.erased_person (person_key, erased_at) VALUES ('P-9', now())",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    fx.touch("P-8", Some((&c.slug, T1)), None, Some("a podcast"))
        .await;
    fx.touch("P-9", Some((&c.slug, T1)), None, Some("a podcast"))
        .await;
    assert_eq!(
        fx.links_of(&c.key).await.len(),
        1,
        "neither erased person got a link"
    );
    let queued: i64 = sqlx::query_scalar("SELECT count(*) FROM campaigns.self_report_unmapped")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(queued, 0, "nor queued their answer");
}

#[tokio::test]
async fn the_consumers_run_while_the_module_is_switched_off() {
    let fx = Fx::new().await;
    let owner = member(1);
    let c = fx.live(&owner, "Touch while off").await;
    fx.keys.person("P-7");
    fx.gate(false).await;
    fx.touch("P-7", Some((&c.slug, T1)), None, None).await;
    assert_eq!(fx.links_of(&c.key).await.len(), 1);
}

#[tokio::test]
async fn an_answer_goes_to_an_alias_a_link_code_or_the_unmapped_queue() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.live(&owner, "Answers").await;
    let other = fx.live(&owner, "Answers other").await;
    for k in ["P-7", "P-8", "P-9"] {
        fx.keys.person(k);
    }
    fx.service
        .add_alias(
            &cx,
            &c.key,
            NewAlias {
                answer: "  The  Podcast ".into(),
            },
        )
        .await
        .unwrap();
    let link: NewTrackedLink = cmd(json!({
        "destination_url": "https://wrapt.example/landing", "utm_source": "newsletter",
        "utm_medium": "email", "code": "ep-12"
    }));
    fx.service.add_link(&cx, &other.key, link).await.unwrap();

    fx.touch("P-7", None, None, Some("the podcast")).await;
    assert_eq!(
        fx.links_of(&c.key).await,
        vec![row("P-7", "self_reported", &[], false)]
    );
    fx.touch("P-8", None, None, Some("EP-12")).await;
    assert_eq!(
        fx.links_of(&other.key).await,
        vec![row("P-8", "code", &[], false)]
    );
    let evidence: serde_json::Value =
        sqlx::query_scalar("SELECT evidence FROM campaigns.lead_link WHERE basis = 'code'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(evidence, json!({"link_code": "ep-12"}));

    // Nothing matches: queued as redacted text and a count, with no person.
    fx.touch("P-9", None, None, Some("A friend, ana@acme.example"))
        .await;
    fx.touch("P-9", None, None, Some("a  FRIEND, ana@acme.example"))
        .await;
    let queue = fx.service.unmapped_answers(&cx).await.unwrap();
    assert_eq!(queue.len(), 1);
    assert_eq!(queue[0].answer, "a friend, [email]");
    assert_eq!(queue[0].count, 2);
    let cols: Vec<String> = sqlx::query_scalar(
        "SELECT column_name FROM information_schema.columns \
         WHERE table_schema = 'campaigns' AND table_name = 'self_report_unmapped'",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert!(cols.iter().all(|c| !c.contains("person")), "{cols:?}");
    assert!(fx.links_of(&c.key).await.iter().all(|l| l.0 != "P-9"));

    // Only people who may write campaigns read or work the queue.
    let guest = fx.cx(crate::support::guest(3));
    assert_eq!(
        fx.service.unmapped_answers(&guest).await.unwrap_err(),
        CampaignsError::Forbidden
    );
    // Mapping it makes an alias, empties the queue and the next such answer links.
    let alias = fx
        .service
        .map_unmapped(
            &cx,
            MapAnswer {
                answer: "A friend, ana@acme.example".into(),
                campaign: c.key.clone(),
            },
        )
        .await
        .unwrap();
    assert_eq!(alias.answer, "a friend, [email]");
    assert!(fx.service.unmapped_answers(&cx).await.unwrap().is_empty());
    fx.touch("P-9", None, None, Some("a friend, ana@acme.example"))
        .await;
    assert_eq!(
        fx.links_of(&c.key).await.last().unwrap(),
        &row("P-9", "self_reported", &[], false)
    );
}

#[tokio::test]
async fn aliases_are_normalised_unique_across_campaigns_and_removable() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let a = fx.live(&owner, "Alias one").await;
    let b = fx.live(&owner, "Alias two").await;
    let alias = fx
        .service
        .add_alias(
            &cx,
            &a.key,
            NewAlias {
                answer: "  Our  Newsletter  ".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(alias.answer, "our newsletter");
    assert_eq!(alias.created_by.name, "Fictional person");
    // The same answer for the same campaign is the same alias.
    fx.service
        .add_alias(
            &cx,
            &a.key,
            NewAlias {
                answer: "OUR NEWSLETTER".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(fx.service.aliases(&cx, &a.key).await.unwrap().len(), 1);
    assert_eq!(
        fx.service
            .add_alias(
                &cx,
                &b.key,
                NewAlias {
                    answer: "our newsletter".into()
                }
            )
            .await
            .unwrap_err(),
        CampaignsError::AliasConflict
    );
    assert!(matches!(
        fx.service
            .add_alias(
                &cx,
                &a.key,
                NewAlias {
                    answer: " \n ".into()
                }
            )
            .await
            .unwrap_err(),
        CampaignsError::Invalid(_)
    ));
    fx.service
        .remove_alias(&cx, &a.key, "Our Newsletter")
        .await
        .unwrap();
    fx.service
        .remove_alias(&cx, &a.key, "Our Newsletter")
        .await
        .unwrap();
    assert!(fx.service.aliases(&cx, &a.key).await.unwrap().is_empty());
    fx.force_status(&a.key, "closed").await;
    assert_eq!(
        fx.service
            .add_alias(&cx, &a.key, NewAlias { answer: "x".into() })
            .await
            .unwrap_err(),
        CampaignsError::Closed
    );
}

#[tokio::test]
async fn a_dismissed_answer_leaves_the_queue_and_stays_out() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.live(&owner, "Dismiss").await;
    fx.keys.person("P-7");
    fx.touch("P-7", Some((&c.slug, T1)), None, Some("No idea"))
        .await;
    assert_eq!(fx.service.unmapped_answers(&cx).await.unwrap().len(), 1);
    fx.service
        .dismiss_unmapped(
            &cx,
            DismissAnswer {
                answer: "no idea".into(),
            },
        )
        .await
        .unwrap();
    assert!(fx.service.unmapped_answers(&cx).await.unwrap().is_empty());
    fx.touch("P-7", Some((&c.slug, T1)), None, Some("No idea"))
        .await;
    assert!(fx.service.unmapped_answers(&cx).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_touch_for_a_merged_person_lands_on_the_survivor() {
    let fx = Fx::new().await;
    let owner = member(1);
    let c = fx.live(&owner, "Merged touch").await;
    fx.keys.person("P-8");
    fx.keys.redirect("P-7", "P-8");
    fx.touch("P-7", Some((&c.slug, T1)), None, None).await;
    assert_eq!(
        fx.links_of(&c.key).await,
        vec![row("P-8", "touch", &["sourced"], false)]
    );
}

#[tokio::test]
async fn merging_moves_links_unites_same_basis_rows_and_keeps_retractions() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let a = fx.live(&owner, "Merge alpha").await;
    let b = fx.live(&owner, "Merge beta").await;
    let d = fx.live(&owner, "Merge delta").await;
    for k in ["P-7", "P-8"] {
        fx.keys.person(k);
    }
    // Alpha: both people have an active touch row. Beta: only the loser has one. Delta: the
    // loser has an active touch and the survivor's retraction stands.
    fx.touch("P-7", Some((&a.slug, T1)), None, None).await;
    fx.touch("P-8", None, Some((&a.slug, T2)), None).await;
    fx.touch("P-7", Some((&b.slug, T1)), None, None).await;
    fx.touch("P-7", Some((&d.slug, T1)), None, None).await;
    fx.service
        .retract_lead(
            &cx,
            &d.key,
            cmd(json!({"person_key": "P-8", "basis": "touch", "reason": "Ours"})),
        )
        .await
        .unwrap();
    // A retraction of the loser also moves.
    fx.service
        .retract_lead(
            &cx,
            &b.key,
            cmd(json!({"person_key": "P-7", "basis": "manual", "reason": "Wrong"})),
        )
        .await
        .unwrap();

    fx.merged("P-7", "P-8").await;

    let alpha = fx.links_of(&a.key).await;
    assert!(alpha.iter().all(|l| l.0 == "P-8"), "{alpha:?}");
    let active: Vec<_> = alpha.iter().filter(|l| !l.3).collect();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].2, ["sourced", "last_non_direct"], "models united");
    let reasons: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT retract_reason FROM campaigns.lead_link l JOIN campaigns.campaign c ON c.id = l.campaign_id \
         WHERE c.number = $1 AND l.retracted_at IS NOT NULL",
    )
    .bind(a.key.trim_start_matches("MC-").parse::<i64>().unwrap())
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(reasons, [Some("merged".to_owned())]);

    let beta = fx.links_of(&b.key).await;
    assert!(beta.iter().all(|l| l.0 == "P-8"));
    assert!(beta.contains(&row("P-8", "touch", &["sourced"], false)));
    assert!(
        beta.contains(&row("P-8", "manual", &[], true)),
        "the retraction moved"
    );

    let delta = fx.links_of(&d.key).await;
    assert!(
        delta.iter().all(|l| l.0 == "P-8" && l.3),
        "the survivor's retraction wins: {delta:?}"
    );
    assert!(
        fx.links_of(&a.key)
            .await
            .iter()
            .chain(&beta)
            .chain(&delta)
            .all(|l| l.0 != "P-7"),
        "nothing is left on the loser"
    );
    // The suppression now guards the survivor.
    fx.keys.redirect("P-7", "P-8");
    fx.touch("P-8", Some((&d.slug, T1)), None, None).await;
    assert!(fx.links_of(&d.key).await.iter().all(|l| l.3));
}

#[tokio::test]
async fn touch_and_merge_end_on_the_survivor_in_either_order() {
    for merge_first in [false, true] {
        let fx = Fx::new().await;
        let owner = member(1);
        let c = fx.live(&owner, "Order").await;
        fx.keys.person("P-8");
        if merge_first {
            // The CRM already follows the redirect when the old touch is delivered.
            fx.merged("P-7", "P-8").await;
            fx.keys.redirect("P-7", "P-8");
            fx.touch("P-7", Some((&c.slug, T1)), None, None).await;
        } else {
            fx.keys.person("P-7");
            fx.touch("P-7", Some((&c.slug, T1)), None, None).await;
            fx.merged("P-7", "P-8").await;
            fx.keys.redirect("P-7", "P-8");
        }
        let rows = fx.links_of(&c.key).await;
        assert_eq!(
            rows,
            vec![row("P-8", "touch", &["sourced"], false)],
            "merge_first={merge_first}"
        );
    }
}

#[tokio::test]
async fn an_explicit_retraction_of_the_loser_suppresses_the_survivors_active_row() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.live(&owner, "Merge suppress").await;
    for k in ["P-7", "P-8"] {
        fx.keys.person(k);
    }
    fx.touch("P-7", Some((&c.slug, T1)), None, None).await;
    fx.touch("P-8", Some((&c.slug, T2)), None, None).await;
    // A genuine correction on the loser only.
    fx.service
        .retract_lead(
            &cx,
            &c.key,
            cmd(json!({"person_key": "P-7", "basis": "touch", "reason": "Not ours"})),
        )
        .await
        .unwrap();
    fx.merged("P-7", "P-8").await;
    let rows = fx.links_of(&c.key).await;
    assert!(
        rows.iter().all(|r| r.0 == "P-8" && r.3),
        "the suppression survives the merge: {rows:?}"
    );
}

#[tokio::test]
async fn a_touch_for_a_loser_key_after_the_merge_is_written_to_the_winner_without_a_port_redirect()
{
    // The merge consumer records a durable redirect, so a late touch for the loser key lands on
    // the winner even when the CRM port still answers with the loser (either delivery order).
    for touch_first in [false, true] {
        let fx = Fx::new().await;
        let owner = member(1);
        let c = fx.live(&owner, "Durable redirect").await;
        for k in ["P-7", "P-8"] {
            fx.keys.person(k);
        }
        if touch_first {
            fx.touch("P-7", Some((&c.slug, T1)), None, None).await;
        }
        fx.merged("P-7", "P-8").await;
        // Replayed and late facts for the loser key.
        fx.touch("P-7", Some((&c.slug, T1)), Some((&c.slug, T2)), None)
            .await;
        let rows = fx.links_of(&c.key).await;
        assert!(
            rows.iter().all(|r| r.0 == "P-8"),
            "touch_first={touch_first}: {rows:?}"
        );
        assert_eq!(rows.iter().filter(|r| !r.3).count(), 1, "{rows:?}");
    }
}

#[tokio::test]
async fn concurrent_aliases_for_one_answer_cannot_both_win() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let a = fx.live(&owner, "Race one").await;
    let b = fx.live(&owner, "Race two").await;
    for round in 0..8 {
        let answer = format!("Podcast {round}");
        let new = || NewAlias {
            answer: answer.clone(),
        };
        let (x, y) = tokio::join!(
            fx.service.add_alias(&cx, &a.key, new()),
            fx.service.add_alias(&cx, &b.key, new())
        );
        let wins = [x.is_ok(), y.is_ok()].iter().filter(|w| **w).count();
        assert_eq!(wins, 1, "round {round}: {x:?} {y:?}");
        let holders: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM campaigns.self_report_alias WHERE answer = lower($1)",
        )
        .bind(&answer)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
        assert_eq!(holders, 1, "round {round}");
    }
}

async fn lead_ids(fx: &Fx, key: &str, person: &str) -> Vec<Uuid> {
    sqlx::query_scalar(
        "SELECT l.id FROM campaigns.lead_link l JOIN campaigns.campaign c ON c.id = l.campaign_id \
         WHERE c.number = $1 AND l.person_key = $2 ORDER BY l.created_at, l.id",
    )
    .bind(key.trim_start_matches("MC-").parse::<i64>().unwrap())
    .bind(person)
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

/// Every row a merge changes in the lead links is logged with the image it had before and the
/// image it has after: the survivor's row that absorbed the loser's (`coalesced`), the loser's row
/// retracted as `merged`, the loser's row that moved, and the durable redirect.
#[tokio::test]
async fn merge_move_logs_before_images() {
    let fx = Fx::new().await;
    let owner = member(1);
    let a = fx.live(&owner, "Log alpha").await;
    let b = fx.live(&owner, "Log beta").await;
    let d = fx.live(&owner, "Log delta").await;
    for k in ["P-7", "P-8"] {
        fx.keys.person(k);
    }
    fx.touch("P-7", Some((&a.slug, T1)), None, None).await;
    fx.touch("P-8", None, Some((&a.slug, T2)), None).await;
    fx.touch("P-7", Some((&b.slug, T1)), None, None).await;
    fx.touch("P-7", Some((&d.slug, T1)), None, None).await;
    fx.service
        .retract_lead(
            &fx.cx(owner.clone()),
            &d.key,
            cmd(json!({"person_key": "P-8", "basis": "touch", "reason": "Ours"})),
        )
        .await
        .unwrap();
    let (a_loser, a_survivor) = (
        lead_ids(&fx, &a.key, "P-7").await[0],
        lead_ids(&fx, &a.key, "P-8").await[0],
    );
    let b_loser = lead_ids(&fx, &b.key, "P-7").await[0];
    let d_loser = lead_ids(&fx, &d.key, "P-7").await[0];

    let record = fx.merged("P-7", "P-8").await;
    let log = fx.moves(record).await;
    assert_eq!(log.len(), 5, "{log:?}");
    let find = |table: &str, row: &str| {
        log.iter()
            .find(|m| m.0 == table && m.1 == row)
            .unwrap_or_else(|| panic!("{table} {row}: {log:?}"))
    };
    // The survivor's row absorbed the loser's: the models were united.
    let l = find("lead_link", &a_survivor.to_string());
    assert_eq!(l.2, "coalesced");
    let (before, after) = (l.3.as_ref().unwrap(), l.4.as_ref().unwrap());
    assert_eq!(before["person_key"], "P-8");
    assert_eq!(before["models"], json!(["last_non_direct"]));
    assert_eq!(after["models"], json!(["sourced", "last_non_direct"]));
    assert!(before["retracted_at"].is_null() && after["retracted_at"].is_null());
    // The loser's row of the same basis stays as history, retracted as merged.
    let l = find("lead_link", &a_loser.to_string());
    assert_eq!(l.2, "retracted");
    let (before, after) = (l.3.as_ref().unwrap(), l.4.as_ref().unwrap());
    assert_eq!(before["person_key"], "P-7");
    assert!(before["retracted_at"].is_null());
    assert_eq!(after["person_key"], "P-8");
    assert_eq!(after["retract_reason"], "merged");
    // A row with no counterpart simply moved.
    let l = find("lead_link", &b_loser.to_string());
    assert_eq!(l.2, "moved");
    assert_eq!(l.3.as_ref().unwrap()["person_key"], "P-7");
    assert_eq!(l.4.as_ref().unwrap()["person_key"], "P-8");
    assert!(l.4.as_ref().unwrap()["retracted_at"].is_null());
    // The survivor's own retraction stands: the loser's active row is retracted as merged.
    let l = find("lead_link", &d_loser.to_string());
    assert_eq!(l.2, "retracted");
    assert_eq!(l.4.as_ref().unwrap()["retract_reason"], "merged");
    // The durable redirect.
    let l = find("person_redirect", "P-7");
    assert_eq!(l.2, "redirected");
    assert_eq!(l.3, None);
    assert_eq!(l.4.as_ref().unwrap()["winner_key"], "P-8");
    // The log names the two people and the campaign it belongs to, for erasure and holds.
    let named: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM campaigns.merge_move WHERE person_keys @> ARRAY['P-7', 'P-8']",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(named, 5);
}

/// The same merge record delivered twice (a redelivery with a new event id) moves and logs once.
#[tokio::test]
async fn a_redelivered_merge_moves_and_logs_once() {
    let fx = Fx::new().await;
    let owner = member(1);
    let c = fx.live(&owner, "Log twice").await;
    for k in ["P-7", "P-8"] {
        fx.keys.person(k);
    }
    fx.touch("P-7", Some((&c.slug, T1)), None, None).await;
    let record = Uuid::now_v7();
    fx.merged_record("P-7", "P-8", record).await;
    let first = fx.moves(record).await;
    assert_eq!(first.len(), 2, "{first:?}");
    let links = fx.links_of(&c.key).await;
    fx.merged_record("P-7", "P-8", record).await;
    assert_eq!(fx.moves(record).await, first);
    assert_eq!(fx.links_of(&c.key).await, links);
}
