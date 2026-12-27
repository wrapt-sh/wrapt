//! Reading and acting on signals (CC5 D1 to D3, E2): the timeline's new kind groups and the
//! revenue data-class filter, the Signals list and its count, the board card's signal and revenue
//! lines, acknowledging and following up, and the company's Revenue panel.

use serde_json::json;
use uuid::Uuid;
use wrapt_core::actor::AgentKind;
use wrapt_crm_api::{
    CompanyFact, CompanyRevenue, CrmError, SignalModule, SignalQuery, SignalState,
};
use wrapt_tasks_api::CreateTask;

use crate::signals_rules::{
    apply, by_domain, customer, exposure, linked_account, movement, usage, world,
};
use crate::support::{Fx, Script, cmd, member, revenue_member, user};

const TWO: &str = "driftwood.example";

fn buying_at(domain: &str, at: &str, with_evidence: bool) -> CompanyFact {
    let mut fact = json!({
        "kind": "web_buying_signal", "fact_id": {"event_id": Uuid::now_v7()},
        "company": {"domain": domain}, "detected_at": at, "pages": ["/pricing"], "people": 2,
        "views": 3, "period_days": 7, "source": "identified",
    });
    if with_evidence {
        fact["evidence"] =
            json!({"module": "web", "target": "/web/companies/C-1", "label": "Web visits"});
    }
    cmd(fact)
}

fn movement_at(id: &str, kind: &str, delta: i64, at: &str) -> CompanyFact {
    let mut fact = serde_json::to_value(movement(id, kind, delta, false, false)).unwrap();
    fact["effective_at"] = json!(at);
    fact["as_of"] = json!(at);
    cmd(fact)
}

/// An exposure to experiment `AB-n`, whose graph entity exists with the given access.
async fn exposure_of(
    fx: &Fx,
    n: i64,
    visibility: &str,
    who: &[wrapt_core::id::UserId],
) -> CompanyFact {
    let experiment = fx.entity("AB", n, "Pricing page", visibility, who).await;
    let mut fact = serde_json::to_value(exposure(n)).unwrap();
    fact["experiment"]["id"] = json!(experiment);
    cmd(fact)
}

fn web_day(date: &str) -> CompanyFact {
    cmd(json!({
        "kind": "web_day", "fact_id": {"event_id": Uuid::now_v7()}, "company": by_domain(),
        "date": date, "people": 2, "pageviews": 9, "key_pages": ["/pricing"],
        "sources": ["identified"], "as_of": "2026-10-28T02:00:00Z",
    }))
}

async fn second_company(fx: &Fx, deal: bool) {
    let mut body = json!({"name": "Driftwood", "website": TWO});
    if deal {
        body["deal"] = json!({"stage": "demo"});
    }
    fx.service
        .create_company(&fx.cx(member(1)), cmd(body))
        .await
        .unwrap();
}

async fn kinds(
    fx: &Fx,
    principal: wrapt_core::principal::Principal,
    groups: &[&str],
) -> Vec<String> {
    let groups: Vec<String> = groups.iter().map(|g| (*g).to_owned()).collect();
    let page = fx
        .service
        .timeline(&fx.cx(principal), "C-1", &groups, None, Some(200))
        .await
        .unwrap();
    let mut out: Vec<String> = page.items.iter().map(|i| i.kind.clone()).collect();
    out.sort();
    out
}

fn query(state: SignalState) -> SignalQuery {
    SignalQuery {
        state: Some(state),
        ..SignalQuery::default()
    }
}

// ------------------------------------------------------------------------------------ D1

#[tokio::test]
async fn revenue_items_are_hidden_without_the_class_and_counted_in_hidden_count() {
    let (fx, _) = world("inbound", Some(2)).await;
    apply(
        &fx,
        movement_at("m-1", "contraction", -30000, "2026-10-28T10:00:00Z"),
    )
    .await;
    let plain = fx
        .service
        .timeline(&fx.cx(member(1)), "C-1", &[], None, None)
        .await
        .unwrap();
    assert!(plain.items.iter().all(|i| i.kind != "revenue.movement"));
    assert_eq!(plain.hidden_count, 1);
    let holder = fx
        .service
        .timeline(&fx.cx(revenue_member(1)), "C-1", &[], None, None)
        .await
        .unwrap();
    let item = holder
        .items
        .iter()
        .find(|i| i.kind == "revenue.movement")
        .expect("the holder reads the movement");
    assert!(
        item.text
            .as_deref()
            .unwrap_or_default()
            .contains("Contraction")
    );
    assert_eq!(holder.hidden_count, 0);
}

#[tokio::test]
async fn the_kind_groups_select_web_product_revenue_ab_and_signal_items() {
    let (fx, company) = world("inbound", Some(2)).await;
    let account = linked_account(&fx, company, 1).await;
    apply(&fx, web_day("2026-10-27")).await;
    apply(
        &fx,
        usage(&account, "2026-10-27", 6, "2026-10-28T02:00:00Z"),
    )
    .await;
    apply(
        &fx,
        movement_at("m-1", "contraction", -30000, "2026-10-28T10:00:00Z"),
    )
    .await;
    apply(&fx, exposure_of(&fx, 7, "org", &[]).await).await;
    apply(
        &fx,
        buying_at("kestrel-robotics.example", "2026-10-28T11:00:00Z", false),
    )
    .await;
    let holder = revenue_member(1);
    assert_eq!(kinds(&fx, holder.clone(), &["web"]).await, ["web.day"]);
    assert_eq!(
        kinds(&fx, holder.clone(), &["product"]).await,
        ["product.week"]
    );
    assert_eq!(
        kinds(&fx, holder.clone(), &["revenue"]).await,
        ["revenue.movement"]
    );
    assert_eq!(kinds(&fx, holder.clone(), &["ab"]).await, ["ab.exposure"]);
    // `signal` is every item a rule marked, whatever its kind: the movement and the exposure and
    // the buying-signal item.
    assert_eq!(
        kinds(&fx, holder.clone(), &["signal"]).await,
        ["ab.exposure", "revenue.movement", "signal"]
    );
    assert_eq!(
        kinds(&fx, holder, &["web", "signal"]).await,
        ["ab.exposure", "revenue.movement", "signal", "web.day"]
    );
    // A member without the class does not see the revenue ones, in any group.
    assert!(kinds(&fx, member(1), &["revenue"]).await.is_empty());
    let err = fx
        .service
        .timeline(&fx.cx(member(1)), "C-1", &["nope".into()], None, None)
        .await
        .unwrap_err();
    assert!(matches!(err, CrmError::Invalid(_)), "{err:?}");
}

#[tokio::test]
async fn the_signals_list_pages_filters_and_hides_what_the_viewer_may_not_read() {
    let (fx, _) = world("inbound", Some(2)).await;
    second_company(&fx, true).await;
    // Newest first: C-2 web (09:00), C-1 web (08:00), C-1 ab (midnight); the revenue one is unreadable.
    apply(
        &fx,
        buying_at("kestrel-robotics.example", "2026-10-28T08:00:00Z", true),
    )
    .await;
    apply(&fx, buying_at(TWO, "2026-10-28T09:00:00Z", false)).await;
    apply(
        &fx,
        movement_at("m-1", "contraction", -30000, "2026-10-28T10:00:00Z"),
    )
    .await;
    apply(&fx, exposure_of(&fx, 7, "org", &[]).await).await;
    let member1 = fx.cx(member(1));

    let all = fx
        .service
        .signals(&member1, query(SignalState::New))
        .await
        .unwrap();
    assert_eq!(
        all.items
            .iter()
            .map(|s| s.company.key.as_str())
            .collect::<Vec<_>>(),
        ["C-2", "C-1", "C-1"],
        "newest first; the revenue signal is not readable"
    );
    assert_eq!(all.hidden_count, 1);
    assert_eq!(all.items[2].source, SignalModule::Ab);
    let web = &all.items[1];
    assert_eq!(web.company.name, "Kestrel Robotics");
    assert_eq!(web.company.stage.as_deref(), Some("inbound"));
    assert_eq!(web.evidence.as_ref().unwrap().target, "/web/companies/C-1");
    assert!(web.text.contains("pricing"), "{}", web.text);

    // Paging has no gaps or duplicates.
    let first = fx
        .service
        .signals(
            &member1,
            SignalQuery {
                limit: Some(2),
                ..query(SignalState::New)
            },
        )
        .await
        .unwrap();
    assert_eq!(first.items.len(), 2);
    let cursor = first.next_cursor.clone().expect("a second page");
    let second = fx
        .service
        .signals(
            &member1,
            SignalQuery {
                limit: Some(2),
                cursor: Some(cursor),
                ..query(SignalState::New)
            },
        )
        .await
        .unwrap();
    assert_eq!(second.items.len(), 1);
    assert!(second.next_cursor.is_none());
    let mut ids: Vec<Uuid> = first
        .items
        .iter()
        .chain(&second.items)
        .map(|s| s.id)
        .collect();
    ids.dedup();
    assert_eq!(ids.len(), 3);

    // Filters.
    let c2 = fx
        .service
        .signals(
            &member1,
            SignalQuery {
                company: Some("C-2".into()),
                ..query(SignalState::New)
            },
        )
        .await
        .unwrap();
    assert_eq!(c2.items.len(), 1);
    let source = fx
        .service
        .signals(
            &member1,
            SignalQuery {
                source: Some(SignalModule::Web),
                ..query(SignalState::New)
            },
        )
        .await
        .unwrap();
    assert_eq!(source.items.len(), 2);
    // A revenue holder reads the revenue signal and nothing is hidden.
    let holder = fx
        .service
        .signals(&fx.cx(revenue_member(1)), query(SignalState::New))
        .await
        .unwrap();
    assert_eq!(holder.items.len(), 4);
    assert_eq!(holder.hidden_count, 0);
    assert!(
        holder
            .items
            .iter()
            .any(|s| s.source == SignalModule::Revenue)
    );

    // `state=new` leaves out acknowledged signals; `all` keeps them; the count follows.
    let id = web.id;
    fx.service.acknowledge_signal(&member1, id).await.unwrap();
    let new = fx
        .service
        .signals(&member1, query(SignalState::New))
        .await
        .unwrap();
    assert_eq!(new.items.len(), 2);
    let everything = fx
        .service
        .signals(&member1, query(SignalState::All))
        .await
        .unwrap();
    assert_eq!(everything.items.len(), 3);
    assert_eq!(
        fx.service
            .signal_count(&member1, SignalState::New, None)
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        fx.service
            .signal_count(&member1, SignalState::All, None)
            .await
            .unwrap(),
        3
    );
    assert_eq!(
        fx.service
            .signal_count(&fx.cx(revenue_member(1)), SignalState::New, None)
            .await
            .unwrap(),
        3
    );
    // Bad input.
    for bad in [
        SignalQuery {
            company: Some("nope".into()),
            ..query(SignalState::New)
        },
        SignalQuery {
            cursor: Some("x".into()),
            ..query(SignalState::New)
        },
        SignalQuery {
            limit: Some(0),
            ..query(SignalState::New)
        },
    ] {
        let err = fx.service.signals(&member1, bad).await.unwrap_err();
        assert!(matches!(err, CrmError::Invalid(_)), "{err:?}");
    }
}

#[tokio::test]
async fn a_signal_on_a_private_experiment_stays_hidden_from_other_members() {
    let (fx, _) = world("inbound", Some(2)).await;
    apply(&fx, exposure_of(&fx, 7, "restricted", &[user(2)]).await).await;
    let hidden = fx
        .service
        .signals(&fx.cx(member(1)), query(SignalState::New))
        .await
        .unwrap();
    assert!(hidden.items.is_empty());
    assert_eq!(hidden.hidden_count, 1);
    assert_eq!(
        fx.service
            .signal_count(&fx.cx(member(1)), SignalState::New, None)
            .await
            .unwrap(),
        0
    );
    let seen = fx
        .service
        .signals(&fx.cx(member(2)), query(SignalState::New))
        .await
        .unwrap();
    assert_eq!(seen.items.len(), 1);
    // An unreadable signal cannot be acknowledged either.
    let err = fx
        .service
        .acknowledge_signal(&fx.cx(member(1)), seen.items[0].id)
        .await
        .unwrap_err();
    assert_eq!(err, CrmError::NotFound);
}

// ------------------------------------------------------------------------------------ D2

#[tokio::test]
async fn the_board_card_carries_the_newest_new_signal_and_revenue_only_for_holders() {
    let (fx, _) = world("inbound", Some(2)).await;
    apply(
        &fx,
        customer("cus_1", 45000, "paying", "2026-10-28T09:00:00Z"),
    )
    .await;
    apply(
        &fx,
        buying_at("kestrel-robotics.example", "2026-10-28T08:00:00Z", false),
    )
    .await;
    apply(
        &fx,
        movement_at("m-1", "contraction", -30000, "2026-10-28T10:00:00Z"),
    )
    .await;
    let card = |board: wrapt_crm_api::Board| {
        board
            .stages
            .into_iter()
            .flat_map(|s| s.cards)
            .find(|c| c.company == "C-1")
            .expect("the card")
    };
    let plain = card(
        fx.service
            .board(&fx.cx(member(1)), "sales", None, None)
            .await
            .unwrap(),
    );
    let line = plain.signal.expect("a signal line");
    assert_eq!(
        line.source,
        SignalModule::Web,
        "the revenue signal is not readable"
    );
    assert!(plain.revenue.is_none());
    let holder = card(
        fx.service
            .board(&fx.cx(revenue_member(1)), "sales", None, None)
            .await
            .unwrap(),
    );
    assert_eq!(
        holder.signal.as_ref().unwrap().source,
        SignalModule::Revenue
    );
    let revenue = holder.revenue.expect("the revenue line");
    assert_eq!(
        (revenue.mrr_cents, revenue.currency.as_str(), revenue.seats),
        (45000, "USD", Some(150))
    );
    // Acknowledging the revenue signal moves the line to the next one; none is left after both.
    let signals = fx
        .service
        .signals(&fx.cx(revenue_member(1)), query(SignalState::New))
        .await
        .unwrap();
    for s in &signals.items {
        fx.service
            .acknowledge_signal(&fx.cx(revenue_member(1)), s.id)
            .await
            .unwrap();
    }
    let after = card(
        fx.service
            .board(&fx.cx(revenue_member(1)), "sales", None, None)
            .await
            .unwrap(),
    );
    assert!(after.signal.is_none());
    // A company that no longer pays has no revenue line.
    apply(&fx, customer("cus_1", 0, "churned", "2026-10-28T11:00:00Z")).await;
    let churned = card(
        fx.service
            .board(&fx.cx(revenue_member(1)), "sales", None, None)
            .await
            .unwrap(),
    );
    assert!(churned.revenue.is_none());
}

// ------------------------------------------------------------------------------------ D3

#[tokio::test]
async fn acknowledging_is_idempotent_emits_once_and_resolves_the_inbox_notice() {
    let (fx, _) = world("inbound", Some(2)).await;
    apply(
        &fx,
        buying_at("kestrel-robotics.example", "2026-10-28T11:00:00Z", false),
    )
    .await;
    fx.run_jobs(false).await;
    assert_eq!(fx.inbox.raised.lock().unwrap().len(), 1);
    let cx = fx.cx(member(1));
    let id = fx
        .service
        .signals(&cx, query(SignalState::New))
        .await
        .unwrap()
        .items[0]
        .id;

    let first = fx.service.acknowledge_signal(&cx, id).await.unwrap();
    assert_eq!(first.id, id);
    let by = first.acknowledged_by.clone().expect("acknowledged by");
    assert_eq!(by.user_id, user(1));
    let at = first.acknowledged_at.expect("acknowledged at");
    // A second call, even by someone else, returns the stored acknowledgement.
    fx.clock.set("2026-10-28T13:00:00Z".parse().unwrap());
    let again = fx
        .service
        .acknowledge_signal(&fx.cx(member(2)), id)
        .await
        .unwrap();
    assert_eq!(again.acknowledged_at, Some(at));
    assert_eq!(again.acknowledged_by.unwrap().user_id, user(1));
    fx.drain().await;
    assert_eq!(fx.events("crm.signal.acknowledged").await.len(), 1);
    fx.run_jobs(false).await;
    assert_eq!(
        fx.inbox.resolved.lock().unwrap().clone(),
        [("crm.signal".to_owned(), id.to_string())]
    );
    assert_eq!(
        fx.service
            .signal_count(&cx, SignalState::New, None)
            .await
            .unwrap(),
        0
    );
    // Unknown ids are not found.
    assert_eq!(
        fx.service
            .acknowledge_signal(&cx, Uuid::now_v7())
            .await
            .unwrap_err(),
        CrmError::NotFound
    );
    // A plain item is not a signal.
    let item: Uuid = sqlx::query_scalar(
        "SELECT id FROM crm.timeline_item WHERE signal_rule_key IS NULL LIMIT 1",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        fx.service.acknowledge_signal(&cx, item).await.unwrap_err(),
        CrmError::NotFound
    );
}

#[tokio::test]
async fn a_resolve_that_fails_once_is_retried_after_acknowledging() {
    let (fx, _) = world("inbound", Some(2)).await;
    apply(
        &fx,
        buying_at("kestrel-robotics.example", "2026-10-28T11:00:00Z", false),
    )
    .await;
    fx.run_jobs(false).await;
    let cx = fx.cx(member(1));
    let id = fx
        .service
        .signals(&cx, query(SignalState::New))
        .await
        .unwrap()
        .items[0]
        .id;
    fx.inbox
        .fail_resolve
        .store(1, std::sync::atomic::Ordering::SeqCst);
    fx.service.acknowledge_signal(&cx, id).await.unwrap();
    fx.run_jobs(true).await;
    assert_eq!(fx.inbox.resolved.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn only_a_direct_grant_acknowledges_for_an_agent_and_a_loop_run_never_does() {
    let (fx, _) = world("inbound", Some(2)).await;
    apply(
        &fx,
        buying_at("kestrel-robotics.example", "2026-10-28T11:00:00Z", false),
    )
    .await;
    let id = fx
        .service
        .signals(&fx.cx(member(1)), query(SignalState::New))
        .await
        .unwrap()
        .items[0]
        .id;
    for (kind, direct) in [(AgentKind::LoopRun, true), (AgentKind::Thread, false)] {
        let err = fx
            .service
            .acknowledge_signal(&fx.agent_cx(kind, direct), id)
            .await
            .unwrap_err();
        assert_eq!(err, CrmError::Forbidden, "{kind:?} {direct}");
    }
    fx.service
        .acknowledge_signal(&fx.agent_cx(AgentKind::Thread, true), id)
        .await
        .unwrap();
}

fn follow_up(request_id: &str) -> wrapt_crm_api::FollowUpSignal {
    cmd(json!({"kind": "follow_up", "due": "2026-11-03", "request_id": request_id}))
}

fn created(script: &Script) -> Vec<CreateTask> {
    script.created.lock().unwrap().clone()
}

async fn world_with_tasks(owner: u128) -> (Fx, std::sync::Arc<Script>) {
    let script = std::sync::Arc::new(Script::default());
    let fx = Fx::with_tasks(script.tasks()).await;
    fx.service
        .create_company(
            &fx.cx(member(1)),
            cmd(json!({
                "name": "Kestrel Robotics", "website": "kestrel-robotics.example",
                "deal": {"stage": "inbound", "owner_id": user(owner)},
            })),
        )
        .await
        .unwrap();
    fx.clock.set("2026-10-28T12:00:00Z".parse().unwrap());
    (fx, script)
}

#[tokio::test]
async fn a_follow_up_sets_the_next_action_with_the_signal_text_and_acknowledges() {
    let (fx, script) = world_with_tasks(2).await;
    apply(
        &fx,
        buying_at("kestrel-robotics.example", "2026-10-28T11:00:00Z", false),
    )
    .await;
    let cx = fx.cx(member(1));
    let signal = fx
        .service
        .signals(&cx, query(SignalState::New))
        .await
        .unwrap()
        .items[0]
        .clone();
    let done = fx
        .service
        .follow_up_signal(&cx, signal.id, follow_up("r-1"))
        .await
        .unwrap();
    assert!(done.acknowledged_at.is_some());
    let tasks = created(&script);
    assert_eq!(tasks.len(), 1);
    let description = tasks[0].description_md.clone().expect("a description");
    assert!(description.contains(&signal.text), "{description}");
    assert!(description.contains("web"), "{description}");
    assert!(description.contains("/r/C-1"), "{description}");
    assert_eq!(
        tasks[0].due_date.map(|d| d.to_string()).as_deref(),
        Some("2026-11-03")
    );
    // A repeated request id makes no second task.
    fx.service
        .follow_up_signal(&cx, signal.id, follow_up("r-1"))
        .await
        .unwrap();
    assert_eq!(created(&script).len(), 1);
}

#[tokio::test]
async fn a_follow_up_on_a_revenue_signal_writes_only_a_neutral_line() {
    let (fx, script) = world_with_tasks(2).await;
    apply(
        &fx,
        movement_at("m-1", "contraction", -30000, "2026-10-28T10:00:00Z"),
    )
    .await;
    let holder = fx.cx(revenue_member(1));
    let signal = fx
        .service
        .signals(&holder, query(SignalState::New))
        .await
        .unwrap()
        .items[0]
        .clone();
    // A member without the class cannot reach it at all.
    assert_eq!(
        fx.service
            .follow_up_signal(&fx.cx(member(1)), signal.id, follow_up("r-1"))
            .await
            .unwrap_err(),
        CrmError::NotFound
    );
    fx.service
        .follow_up_signal(&holder, signal.id, follow_up("r-2"))
        .await
        .unwrap();
    let tasks = created(&script);
    assert_eq!(tasks.len(), 1);
    assert_eq!(
        tasks[0].description_md.as_deref(),
        Some("Follow-up on a revenue signal: /r/C-1")
    );
}

#[tokio::test]
async fn a_follow_up_on_an_experiment_signal_is_neutral_too() {
    let (fx, script) = world_with_tasks(2).await;
    apply(&fx, exposure_of(&fx, 7, "org", &[]).await).await;
    let cx = fx.cx(member(1));
    let signal = fx
        .service
        .signals(&cx, query(SignalState::New))
        .await
        .unwrap()
        .items[0]
        .clone();
    fx.service
        .follow_up_signal(&cx, signal.id, follow_up("r-1"))
        .await
        .unwrap();
    assert_eq!(
        created(&script)[0].description_md.as_deref(),
        Some("Follow-up on an A/B test signal: /r/C-1")
    );
}

#[tokio::test]
async fn a_follow_up_without_an_open_deal_is_a_conflict_and_leaves_the_signal_new() {
    let (fx, script) = world_with_tasks(2).await;
    second_company(&fx, false).await;
    apply(&fx, buying_at(TWO, "2026-10-28T11:00:00Z", false)).await;
    let cx = fx.cx(member(1));
    let signal = fx
        .service
        .signals(&cx, query(SignalState::New))
        .await
        .unwrap()
        .items[0]
        .clone();
    let err = fx
        .service
        .follow_up_signal(&cx, signal.id, follow_up("r-1"))
        .await
        .unwrap_err();
    assert_eq!(err, CrmError::NoOpenDeal);
    assert!(created(&script).is_empty());
    assert_eq!(
        fx.service
            .signal_count(&cx, SignalState::New, None)
            .await
            .unwrap(),
        1
    );
}

// ------------------------------------------------------------------------------------ E2

fn customer_in(
    ref_: &str,
    currency: &str,
    mrr: i64,
    plan: &str,
    interval: &str,
    seats: u32,
) -> CompanyFact {
    let mut fact =
        serde_json::to_value(customer(ref_, mrr, "paying", "2026-10-28T09:00:00Z")).unwrap();
    fact["currency"] = json!(currency);
    fact["plan"] = json!(plan);
    fact["billing_interval"] = json!(interval);
    fact["seats"] = json!(seats);
    cmd(fact)
}

#[tokio::test]
async fn the_revenue_panel_is_none_hidden_or_shown_with_totals_per_currency() {
    let (fx, _) = world("inbound", Some(2)).await;
    let holder = fx.cx(revenue_member(1));
    let plain = fx.cx(member(1));
    assert_eq!(
        fx.service.company_revenue(&holder, "C-1").await.unwrap(),
        CompanyRevenue::None
    );
    assert_eq!(
        fx.service.company_revenue(&plain, "C-1").await.unwrap(),
        CompanyRevenue::None
    );

    apply(
        &fx,
        customer_in("cus_usd", "USD", 45000, "Business", "month", 150),
    )
    .await;
    apply(
        &fx,
        customer_in("cus_eur", "EUR", 20000, "Starter", "year", 40),
    )
    .await;
    for n in 1..=6 {
        apply(
            &fx,
            movement_at(
                &format!("m-{n}"),
                "expansion",
                1000,
                &format!("2026-10-2{n}T10:00:00Z"),
            ),
        )
        .await;
    }
    assert_eq!(
        fx.service.company_revenue(&plain, "C-1").await.unwrap(),
        CompanyRevenue::Hidden
    );
    let CompanyRevenue::Shown {
        totals,
        customers,
        movements,
        ..
    } = fx.service.company_revenue(&holder, "C-1").await.unwrap()
    else {
        panic!("shown");
    };
    assert_eq!(totals.len(), 2);
    let eur = &totals[0];
    assert_eq!(
        (
            eur.currency.as_str(),
            eur.mrr_cents,
            eur.arr_cents,
            eur.seats
        ),
        ("EUR", 20000, 240_000, 40)
    );
    assert_eq!(eur.plans, ["Starter"]);
    assert_eq!(eur.intervals, ["year"]);
    let usd = &totals[1];
    assert_eq!(
        (
            usd.currency.as_str(),
            usd.mrr_cents,
            usd.arr_cents,
            usd.seats
        ),
        ("USD", 45000, 540_000, 150)
    );
    assert_eq!(usd.status.as_str(), "paying");
    assert_eq!(
        usd.paying_since.map(|d| d.to_string()).as_deref(),
        Some("2025-03-01")
    );
    assert_eq!(customers.len(), 2);
    assert_eq!(movements.len(), 5, "the five newest");
    assert!(
        movements
            .windows(2)
            .all(|w| w[0].occurred_at >= w[1].occurred_at)
    );
    assert_eq!(
        movements[0].occurred_at.to_string().get(..10),
        Some("2026-10-26")
    );
    // Unknown and unreadable companies are not found.
    assert_eq!(
        fx.service
            .company_revenue(&holder, "C-99")
            .await
            .unwrap_err(),
        CrmError::NotFound
    );
}

/// A probe that says every module is on except Revenue.
struct RevenueOff;

impl wrapt_plugins_api::ModuleProbe for RevenueOff {
    fn enabled(&self, module_id: &str) -> bool {
        module_id != wrapt_revenue_api::MODULE
    }
}

#[tokio::test]
async fn the_revenue_panel_is_stale_only_while_the_revenue_plugin_is_off() {
    let (fx, _) = world("inbound", Some(2)).await;
    let holder = fx.cx(revenue_member(1));
    apply(
        &fx,
        customer("cus_old", 10000, "paying", "2026-10-20T09:00:00Z"),
    )
    .await;
    apply(
        &fx,
        customer("cus_new", 20000, "paying", "2026-10-28T09:00:00Z"),
    )
    .await;
    let CompanyRevenue::Shown {
        totals: on_totals,
        stale_since,
        ..
    } = fx.service.company_revenue(&holder, "C-1").await.unwrap()
    else {
        panic!("shown");
    };
    assert_eq!(stale_since, None, "Revenue is on");

    let off = wrapt_crm::service(wrapt_crm::CrmDeps {
        availability: std::sync::Arc::new(RevenueOff),
        ..fx.deps.clone()
    });
    let CompanyRevenue::Shown {
        totals,
        stale_since,
        ..
    } = off.company_revenue(&holder, "C-1").await.unwrap()
    else {
        panic!("shown");
    };
    assert_eq!(totals, on_totals, "the figures do not change");
    assert_eq!(
        stale_since
            .map(|t| t.to_string())
            .as_deref()
            .map(|t| &t[..10]),
        Some("2026-10-28"),
        "the newest as_of"
    );
}

// ---------------------------------------------------------------- review M1: owner filter

#[tokio::test]
async fn the_signals_list_and_count_filter_by_the_company_owner_and_at_me() {
    let (fx, _) = world("inbound", Some(2)).await;
    // C-1 has no company owner in `world`; give it one so the owner is deterministic.
    let c1 = fx.service.company(&fx.cx(member(1)), "C-1").await.unwrap();
    fx.service
        .update_company(
            &fx.cx(member(1)),
            "C-1",
            serde_json::from_value(json!({"owner_id": user(2)})).unwrap(),
            Some(c1.version),
        )
        .await
        .unwrap();
    fx.service
        .create_company(
            &fx.cx(member(1)),
            cmd(json!({"name": "Driftwood", "website": TWO, "owner_id": user(3)})),
        )
        .await
        .unwrap();
    apply(
        &fx,
        buying_at("kestrel-robotics.example", "2026-10-28T08:00:00Z", false),
    )
    .await;
    apply(&fx, buying_at(TWO, "2026-10-28T09:00:00Z", false)).await;
    let owned = |owner: Option<String>| SignalQuery {
        owner,
        ..query(SignalState::New)
    };
    let keys = |page: wrapt_crm_api::SignalPage| {
        page.items
            .iter()
            .map(|s| s.company.key.clone())
            .collect::<Vec<_>>()
    };
    let by = |p: wrapt_core::principal::Principal, owner: Option<String>| {
        let cx = fx.cx(p);
        let service = std::sync::Arc::clone(&fx.service);
        async move {
            (
                service.signals(&cx, owned(owner.clone())).await.unwrap(),
                service
                    .signal_count(&cx, SignalState::New, owner)
                    .await
                    .unwrap(),
            )
        }
    };
    let (all, n) = by(member(1), None).await;
    assert_eq!((keys(all), n), (vec!["C-2".into(), "C-1".into()], 2));
    let (c1, n) = by(member(1), Some(user(2).to_string())).await;
    assert_eq!((keys(c1), n), (vec!["C-1".into()], 1));
    let (c2, n) = by(member(3), Some("@me".into())).await;
    assert_eq!((keys(c2), n), (vec!["C-2".into()], 1));
    let (none, n) = by(member(1), Some("@me".into())).await;
    assert_eq!((keys(none), n), (Vec::<String>::new(), 0));
    let bad = fx
        .service
        .signals(&fx.cx(member(1)), owned(Some("nobody".into())))
        .await;
    assert!(matches!(bad, Err(CrmError::Invalid(_))));
}
