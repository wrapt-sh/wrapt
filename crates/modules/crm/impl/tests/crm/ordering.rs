//! Concurrent moves keep ranks distinct and never deadlock (CC4 B3, D4: advisory column lock
//! before row locks). Run in a loop locally; see the plan's "Done when" for B3.

use std::time::Duration;

use serde_json::json;
use sqlx::Row;
use wrapt_crm_api::{CrmError, Deal};

use crate::support::{Fx, cmd, member};

async fn seed(fx: &Fx, names: &[&str]) {
    let cx = fx.cx(member(1));
    for name in names {
        fx.service
            .create_company(&cx, cmd(json!({"name": name, "deal": {}})))
            .await
            .unwrap();
    }
}

async fn order(fx: &Fx, stage: &str) -> Vec<(String, String)> {
    sqlx::query(
        "SELECT 'D-' || d.number AS key, d.rank FROM crm.deal d JOIN crm.stage s ON s.id = d.stage_id \
         WHERE s.key = $1 AND d.status = 'open' AND d.deleted_at IS NULL ORDER BY d.rank",
    )
    .bind(stage)
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get("key"), r.get("rank")))
    .collect()
}

fn finished<T>(outcome: Result<T, tokio::time::error::Elapsed>) -> T {
    outcome.expect("the concurrent moves deadlocked")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_concurrent_moves_into_one_gap_get_distinct_ranks() {
    let fx = Fx::new().await;
    // Demo holds D-1 and D-2; D-3 and D-4 both want the gap after D-1.
    seed(&fx, &["A Co", "B Co", "C Co", "D Co"]).await;
    let cx = fx.cx(member(1));
    for key in ["D-2", "D-1"] {
        fx.service
            .move_deal(&cx, key, cmd(json!({"stage": "demo"})), None)
            .await
            .unwrap();
    }
    assert_eq!(
        order(&fx, "demo")
            .await
            .into_iter()
            .map(|r| r.0)
            .collect::<Vec<_>>(),
        ["D-1", "D-2"]
    );
    let (a, b) = (fx.service.clone(), fx.service.clone());
    let (cx_a, cx_b) = (fx.cx(member(1)), fx.cx(member(2)));
    let (ra, rb) = finished(
        tokio::time::timeout(Duration::from_secs(30), async {
            tokio::join!(
                tokio::spawn(async move {
                    a.move_deal(
                        &cx_a,
                        "D-3",
                        cmd(json!({"stage": "demo", "after": "D-1"})),
                        None,
                    )
                    .await
                }),
                tokio::spawn(async move {
                    b.move_deal(
                        &cx_b,
                        "D-4",
                        cmd(json!({"stage": "demo", "after": "D-1"})),
                        None,
                    )
                    .await
                })
            )
        })
        .await,
    );
    let (da, db): (Deal, Deal) = (ra.unwrap().unwrap(), rb.unwrap().unwrap());
    assert_ne!(da.rank, db.rank);
    let rows = order(&fx, "demo").await;
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0].0, "D-1");
    assert_eq!(rows[3].0, "D-2");
    let ranks: std::collections::BTreeSet<_> = rows.iter().map(|r| r.1.clone()).collect();
    assert_eq!(ranks.len(), 4, "{rows:?}");
}

/// A reorder in one column and a move out of it started together, in either order.
async fn reorder_against_cross_column(first_is_reorder: bool) {
    let fx = Fx::new().await;
    seed(&fx, &["A Co", "B Co", "C Co"]).await;
    let cx = fx.cx(member(1));
    // Demo has D-3; Inbound has D-2 above D-1.
    fx.service
        .move_deal(&cx, "D-3", cmd(json!({"stage": "demo"})), None)
        .await
        .unwrap();
    let (a, b) = (fx.service.clone(), fx.service.clone());
    let (cx_a, cx_b) = (fx.cx(member(1)), fx.cx(member(2)));
    let reorder = async move {
        a.move_deal(&cx_a, "D-2", cmd(json!({"after": "D-1"})), None)
            .await
    };
    let cross = async move {
        b.move_deal(
            &cx_b,
            "D-1",
            cmd(json!({"stage": "demo", "after": "D-3"})),
            None,
        )
        .await
    };
    let (r, c) = finished(
        tokio::time::timeout(Duration::from_secs(30), async {
            if first_is_reorder {
                let (r, c) = tokio::join!(tokio::spawn(reorder), tokio::spawn(cross));
                (r.unwrap(), c.unwrap())
            } else {
                let (c, r) = tokio::join!(tokio::spawn(cross), tokio::spawn(reorder));
                (r.unwrap(), c.unwrap())
            }
        })
        .await,
    );
    // The cross-column move always succeeds. The reorder either ran first, or found its anchor
    // gone from the column and said so; neither deadlocks nor corrupts the order.
    c.unwrap();
    match r {
        Ok(_) => {}
        Err(CrmError::Invalid(errors)) => assert_eq!(errors[0].pointer, "/after"),
        Err(other) => panic!("unexpected {other:?}"),
    }
    let demo: Vec<_> = order(&fx, "demo").await.into_iter().map(|r| r.0).collect();
    assert_eq!(demo, ["D-3", "D-1"]);
    let inbound = order(&fx, "inbound").await;
    assert_eq!(inbound.len(), 1);
    assert_eq!(inbound[0].0, "D-2");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reorder_and_a_cross_column_move_finish_without_deadlock_reorder_first() {
    reorder_against_cross_column(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reorder_and_a_cross_column_move_finish_without_deadlock_move_first() {
    reorder_against_cross_column(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn opposite_cross_column_moves_with_cross_anchors_do_not_deadlock() {
    let fx = Fx::new().await;
    seed(&fx, &["A Co", "B Co"]).await;
    let cx = fx.cx(member(1));
    fx.service
        .move_deal(&cx, "D-2", cmd(json!({"stage": "demo"})), None)
        .await
        .unwrap();
    // D-1 (Inbound) goes to Demo after D-2 while D-2 (Demo) goes to Inbound after D-1.
    let (a, b) = (fx.service.clone(), fx.service.clone());
    let (cx_a, cx_b) = (fx.cx(member(1)), fx.cx(member(2)));
    let (x, y) = finished(
        tokio::time::timeout(Duration::from_secs(30), async {
            tokio::join!(
                tokio::spawn(async move {
                    a.move_deal(
                        &cx_a,
                        "D-1",
                        cmd(json!({"stage": "demo", "after": "D-2"})),
                        None,
                    )
                    .await
                }),
                tokio::spawn(async move {
                    b.move_deal(
                        &cx_b,
                        "D-2",
                        cmd(json!({"stage": "inbound", "after": "D-1"})),
                        None,
                    )
                    .await
                })
            )
        })
        .await,
    );
    for r in [x.unwrap(), y.unwrap()] {
        match r {
            Ok(_) => {}
            Err(CrmError::Invalid(errors)) => {
                assert!(["/after", "/before"].contains(&errors[0].pointer.as_str()));
            }
            Err(other) => panic!("unexpected {other:?}"),
        }
    }
    // Whatever interleaving happened, every open deal is in exactly one column with its own rank.
    let total = order(&fx, "inbound").await.len() + order(&fx, "demo").await.len();
    assert_eq!(total, 2);
}

#[tokio::test]
async fn restoring_a_company_whose_old_rank_was_taken_gets_a_fresh_rank() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    seed(&fx, &["Kestrel Robotics"]).await;
    let stage: String = fx
        .scalar("SELECT s.key FROM crm.deal d JOIN crm.stage s ON s.id = d.stage_id")
        .await;
    // The only deal in its column goes to the trash; another company takes the rank.
    fx.service.delete_company(&cx, "C-1", None).await.unwrap();
    seed(&fx, &["Harbor Freight Example"]).await;
    assert_eq!(order(&fx, &stage).await.len(), 1);
    fx.service.restore_company(&cx, "C-1").await.unwrap();
    let ranks = order(&fx, &stage).await;
    assert_eq!(ranks.len(), 2, "{ranks:?}");
    assert_ne!(ranks[0].1, ranks[1].1, "{ranks:?}");
    // The restored deal sits on top; retrying changes nothing.
    assert_eq!(ranks[0].0, "D-1", "{ranks:?}");
}
