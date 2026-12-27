//! A CRM request never holds one pool connection while it asks for a second one: on a pool of
//! one connection (the registry stand-in reads through that pool) each write below would wait
//! for its own connection until the checkout timed out (the 503 "request took too long").

use serde_json::json;
use uuid::Uuid;

use crate::support::{Fx, cmd, member_in};

/// One project with a deal, and a caller confined to it (isolation on, so the registry is asked).
async fn world() -> (Fx, wrapt_core::principal::Principal, Uuid) {
    in_world(Fx::new().await).await
}

async fn in_world(fx: Fx) -> (Fx, wrapt_core::principal::Principal, Uuid) {
    let (a, _) = fx.two_projects().await;
    fx.project_created(a, "halcyon", "USD").await;
    fx.drain().await;
    let who = member_in(1, &[a]);
    fx.service
        .create_company(
            &fx.cx(who.clone()),
            cmd(json!({"name": "Pool Co", "project": "halcyon", "deal": {}})),
        )
        .await
        .unwrap();
    (fx, who, a)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deal_move_needs_only_one_connection_at_a_time() {
    let (fx, who, _) = world().await;
    let small = fx.pool_of_one();
    let cx = fx.cx(who);
    let moved = small
        .move_deal(&cx, "D-1", cmd(json!({"stage": "demo"})), None)
        .await
        .unwrap();
    assert_eq!(moved.stage, "demo");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closing_a_deal_needs_only_one_connection_at_a_time() {
    let (fx, who, _) = world().await;
    let small = fx.pool_of_one();
    let cx = fx.cx(who);
    let closed = small
        .close_deal(&cx, "D-1", cmd(json!({"outcome": "won"})), None)
        .await
        .unwrap();
    assert_eq!(closed.stage, "won");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reading_a_deal_and_its_board_need_only_one_connection_at_a_time() {
    let (fx, who, _) = world().await;
    let small = fx.pool_of_one();
    let cx = fx.cx(who);
    let deal = small.deal(&cx, "D-1").await.unwrap();
    let board = small.board(&cx, &deal.pipeline, None, None).await.unwrap();
    assert!(board.stages.iter().any(|s| !s.cards.is_empty()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_next_action_needs_only_one_connection_at_a_time() {
    let script = std::sync::Arc::new(crate::support::Script::default());
    let (fx, who, _) = in_world(Fx::with_tasks(script.tasks()).await).await;
    let small = fx.pool_of_one();
    let cx = fx.cx(who);
    small
        .set_next_action(
            &cx,
            "D-1",
            cmd(json!({"kind": "meeting", "due": "2026-11-03", "request_id": "pool-1"})),
        )
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_merged_deals_key_reads_its_survivor_on_one_connection() {
    let (fx, who, _) = world().await;
    let cx = fx.cx(who);
    fx.service
        .create_company(
            &cx,
            cmd(json!({"name": "Merge Pool Co", "project": "halcyon", "deal": {}})),
        )
        .await
        .unwrap();
    let admin = fx.cx(crate::support::admin_all(1));
    fx.service
        .merge_company(&admin, "C-2", cmd(json!({"into": "C-1"})), None)
        .await
        .unwrap();
    let small = fx.pool_of_one();
    let deal = small.deal(&cx, "D-2").await.unwrap();
    assert_eq!(deal.key, "D-1");
    assert_eq!(deal.redirected_from.as_deref(), Some("D-2"));
}

// PJ8i: the registry answers from a pool of its own, so the writers that ask for the currency or
// the archived state inside their transaction (after `lock_money`) cannot starve the main pool.
// Each test below holds the writer's whole pool at one connection.

mod own_lookup_pool {
    use serde_json::json;
    use std::time::Duration;
    use wrapt_crm_api::CrmError;
    use wrapt_projects_api::DEFAULT_PROJECT_ID;

    use crate::pricing_deals::with_offer;
    use crate::support::{admin_all, cmd, member};

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn deal_create_update_and_reopen_need_one_main_connection() {
        let (fx, who, _) = super::world().await;
        let small = fx.pool_of_one_with_lookup();
        let cx = fx.cx(who);
        let deal = small
            .update_deal(&cx, "D-1", cmd(json!({"value_cents": 120_000})), None)
            .await
            .unwrap();
        assert_eq!(deal.value_cents, Some(120_000));
        small
            .close_deal(&cx, "D-1", cmd(json!({"outcome": "lost"})), None)
            .await
            .unwrap();
        let reopened = small
            .reopen_deal(&cx, "D-1", cmd(json!({"stage": "demo"})), None)
            .await
            .unwrap();
        assert_eq!(reopened.stage, "demo");
        small
            .close_deal(&cx, "D-1", cmd(json!({"outcome": "lost"})), None)
            .await
            .unwrap();
        let created = small
            .create_deal(&cx, cmd(json!({"company": "C-1"})))
            .await
            .unwrap();
        assert_eq!(created.company.key, "C-1");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn company_and_person_writes_need_one_main_connection() {
        let (fx, who, _) = super::world().await;
        let small = fx.pool_of_one_with_lookup();
        let cx = fx.cx(who);
        small
            .create_company(
                &cx,
                cmd(json!({"name": "Second Pool Co", "project": "halcyon", "deal": {}})),
            )
            .await
            .unwrap();
        small
            .update_company(&cx, "C-2", cmd(json!({"source": "fair"})), None)
            .await
            .unwrap();
        let person = small
            .create_person(
                &cx,
                cmd(json!({"full_name": "Lena Park", "project": "halcyon"})),
            )
            .await
            .unwrap();
        let admin = fx.cx(admin_all(1));
        small
            .update_person(
                &admin,
                &person.key,
                cmd(json!({"full_name": "Lena M. Park"})),
                None,
            )
            .await
            .unwrap();
        small.delete_company(&cx, "C-2", None).await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn merging_companies_needs_one_main_connection() {
        let (fx, who, _) = super::world().await;
        let cx = fx.cx(who);
        fx.service
            .create_company(
                &cx,
                cmd(json!({"name": "Loser Co", "project": "halcyon", "deal": {}})),
            )
            .await
            .unwrap();
        let small = fx.pool_of_one_with_lookup();
        let admin = fx.cx(admin_all(1));
        let merged = small
            .merge_company(&admin, "C-2", cmd(json!({"into": "C-1"})), None)
            .await
            .unwrap();
        assert_eq!(merged.key, "C-1");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn repricing_and_linking_need_one_main_connection() {
        let fx = with_offer().await;
        let small = fx.pool_of_one_with_lookup();
        let cx = fx.cx(member(1));
        let deal = small
            .update_deal(&cx, "D-1", cmd(json!({"price_id": "price_team"})), None)
            .await
            .unwrap();
        assert!(deal.value_cents.is_some());
        // Repricing: a rule save re-evaluates the deals under the currency lock.
        let admin = fx.cx(crate::support::admin(9));
        let rule = crate::pricing_deals::rule(crate::pricing_deals::team_offer());
        small
            .update_pipeline(&admin, "sales", cmd(rule), None)
            .await
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_archived_project_is_refused_on_one_main_connection() {
        let (fx, who, a) = super::world().await;
        fx.projects.archive(a);
        // The stand-in copies the project list when it is built, so archive first.
        let small = fx.pool_of_one_with_lookup();
        let cx = fx.cx(who);
        let err = small
            .create_company(
                &cx,
                cmd(json!({"name": "Late Co", "project": "halcyon", "deal": {}})),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, CrmError::Project(_)), "{err:?}");
    }

    /// M6 on a pool of one: a write waits for a currency change in progress (holding its one
    /// connection, while the registry answers from its own pool) and then prices in the currency
    /// the change left, never the old one.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_write_on_one_connection_waits_for_a_currency_change_and_sees_it() {
        let fx = with_offer().await;
        let small = fx.pool_of_one_with_lookup();
        let mut change = fx.test.admin().begin().await.unwrap();
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(wrapt_projects_api::currency_lock_name(DEFAULT_PROJECT_ID))
            .execute(&mut *change)
            .await
            .unwrap();
        let cx = fx.cx(member(1));
        let write = tokio::spawn(async move {
            small
                .update_deal(&cx, "D-1", cmd(json!({"price_id": "price_team"})), None)
                .await
        });
        tokio::time::sleep(Duration::from_millis(800)).await;
        assert!(!write.is_finished(), "the write should wait for the change");
        sqlx::query("UPDATE projects.project SET currency = 'EUR' WHERE id = $1")
            .bind(DEFAULT_PROJECT_ID)
            .execute(&mut *change)
            .await
            .unwrap();
        change.commit().await.unwrap();
        let done = tokio::time::timeout(Duration::from_secs(20), write)
            .await
            .expect("the write finishes once the change is over")
            .unwrap();
        // The dollar price is not offered in a euro project.
        match done.unwrap_err() {
            CrmError::Invalid(errors) => assert_eq!(errors[0].code, "crm.price_not_offered"),
            other => panic!("expected field errors, got {other:?}"),
        }
    }
}
