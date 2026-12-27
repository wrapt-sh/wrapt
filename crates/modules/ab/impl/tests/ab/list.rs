//! A5: list views and filters, summaries for a task, search and the `proposed_in` backlinks.

use uuid::Uuid;
use wrapt_ab_api::{
    CreateExperiment, ExperimentSummary, ListExperiments, ListView, MetricRole, Surface,
    UpdateExperiment,
};
use wrapt_core::page::Limit;
use wrapt_core::query::{Condition, Filter, Op, QueryRequest, Scalar, Value};
use wrapt_graph::{LinkDirection, LinksQuery};

use crate::registry::{free, input, metric};
use crate::support::{Fx, admin, guest, member, user};

fn cond(field: &str, op: Op, value: Value) -> Filter {
    Filter::Condition(Condition {
        field: field.to_owned(),
        op,
        value,
    })
}

fn text(s: &str) -> Value {
    Value::String(s.to_owned())
}

fn view(v: ListView, filter: Option<Filter>) -> ListExperiments {
    ListExperiments {
        view: v,
        query: QueryRequest {
            filter,
            ..Default::default()
        },
    }
}

#[derive(Debug)]
struct Keys(Vec<String>);

impl Keys {
    fn len(&self) -> usize {
        self.0.len()
    }
}

impl<const N: usize> PartialEq<[&String; N]> for Keys {
    fn eq(&self, other: &[&String; N]) -> bool {
        self.0.len() == N && self.0.iter().zip(other).all(|(a, b)| a == *b)
    }
}

async fn keys(fx: &Fx, who: wrapt_core::principal::Principal, req: ListExperiments) -> Keys {
    let page = fx.service.list(&fx.cx(who), req).await.unwrap();
    let mut keys: Vec<_> = page.items.into_iter().map(|i| i.key).collect();
    keys.sort_by_key(|k| k[3..].parse::<i64>().unwrap());
    Keys(keys)
}

/// Creates `n` draft experiments from fresh tasks and returns their keys.
async fn drafts(fx: &Fx, n: usize) -> Vec<String> {
    let cx = fx.cx(member(1));
    let mut out = Vec::new();
    for _ in 0..n {
        let task = fx.task("todo").await;
        out.push(fx.service.create(&cx, input(&task)).await.unwrap().key);
    }
    out
}

async fn set_status(fx: &Fx, key: &str, status: &str) {
    sqlx::query("UPDATE experiments.experiment SET status = $2, archived_at = CASE WHEN $2 = 'archived' THEN now() END WHERE number = $1")
        .bind(key[3..].parse::<i64>().unwrap())
        .bind(status)
        .execute(fx.test.admin())
        .await
        .unwrap();
}

#[tokio::test]
async fn views_are_running_drafts_past_and_all_by_status() {
    let fx = Fx::new().await;
    let k = drafts(&fx, 7).await;
    for (key, status) in [
        (&k[1], "review"),
        (&k[2], "running"),
        (&k[3], "stopped"),
        (&k[4], "decided"),
        (&k[5], "archived"),
    ] {
        set_status(&fx, key, status).await;
    }
    let who = member(2);
    assert_eq!(
        keys(&fx, who.clone(), view(ListView::Running, None)).await,
        [&k[2]]
    );
    assert_eq!(
        keys(&fx, who.clone(), view(ListView::Drafts, None)).await,
        [&k[0], &k[1], &k[6]]
    );
    assert_eq!(
        keys(&fx, who.clone(), view(ListView::Past, None)).await,
        [&k[3], &k[4], &k[5]]
    );
    assert_eq!(keys(&fx, who, view(ListView::All, None)).await.len(), 7);
}

#[tokio::test]
async fn filters_owner_surface_property_metric_origin_task_and_text() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let t1 = fx.task("todo").await;
    let t2 = fx.task("todo").await;
    let mut a = input(&t1);
    a.owner_id = Some(user(2));
    a.property = Some("web-app".into());
    a.metrics = vec![metric("signup_rate", MetricRole::Primary)];
    let a = fx.service.create(&cx, a).await.unwrap();
    let mut b = input(&t2);
    b.surface = Some(Surface::Product);
    b.title = "Onboarding checklist".into();
    b.hypothesis =
        "If onboarding shows a checklist then activation rises because users see next steps."
            .into();
    b.results_mode = Some(wrapt_ab_api::ResultsMode::Manual);
    b.metrics = vec![free("Activation within a week", MetricRole::Primary)];
    let b = fx.service.create(&cx, b).await.unwrap();
    let who = member(5);
    let by = |f: Filter| view(ListView::All, Some(f));
    assert_eq!(
        keys(
            &fx,
            who.clone(),
            by(cond("owner", Op::Eq, Value::String(user(2).to_string())))
        )
        .await,
        [&a.key]
    );
    assert_eq!(
        keys(
            &fx,
            who.clone(),
            by(cond("surface", Op::Eq, text("product")))
        )
        .await,
        [&b.key]
    );
    assert_eq!(
        keys(
            &fx,
            who.clone(),
            by(cond("property", Op::Eq, text("web-app")))
        )
        .await,
        [&a.key]
    );
    assert_eq!(
        keys(
            &fx,
            who.clone(),
            by(cond(
                "metric",
                Op::ContainsAny,
                Value::List(vec![Scalar::String("signup_rate".into())])
            ))
        )
        .await,
        [&a.key]
    );
    assert_eq!(
        keys(
            &fx,
            who.clone(),
            by(cond(
                "metric",
                Op::ContainsAny,
                Value::List(vec![Scalar::String("Activation within a week".into())])
            ))
        )
        .await,
        [&b.key]
    );
    assert_eq!(
        keys(&fx, who.clone(), by(cond("origin_task", Op::Eq, text(&t2)))).await,
        [&b.key]
    );
    let mut q = view(ListView::All, None);
    q.query.text = Some("checklist".into());
    assert_eq!(keys(&fx, who.clone(), q).await, [&b.key]);
    let mut q = view(ListView::All, None);
    q.query.text = Some("Activation".into());
    assert_eq!(
        keys(&fx, who, q).await,
        [&b.key],
        "metric names are searched"
    );
}

#[tokio::test]
async fn filters_decision_has_alert_and_needs_decision() {
    let fx = Fx::new().await;
    let k = drafts(&fx, 4).await;
    for key in &k[..3] {
        set_status(&fx, key, "stopped").await;
    }
    set_status(&fx, &k[3], "running").await;
    let n = |key: &String| key[3..].parse::<i64>().unwrap();
    // k[0] decided with a decision row, k[1] stopped without one, k[2] stopped with an alert.
    sqlx::query("UPDATE experiments.experiment SET status = 'decided' WHERE number = $1")
        .bind(n(&k[0]))
        .execute(fx.test.admin())
        .await
        .unwrap();
    sqlx::query("INSERT INTO experiments.decision (id, experiment_id, outcome, variant_key, rationale, decided_by) SELECT $1, id, 'ship', 'B', 'B won on signups', $2::uuid FROM experiments.experiment WHERE number = $3")
        .bind(Uuid::now_v7())
        .bind(crate::support::SYSTEM)
        .bind(n(&k[0]))
        .execute(fx.test.admin())
        .await
        .unwrap();
    sqlx::query("INSERT INTO experiments.alert (id, experiment_id, kind) SELECT $1, id, 'srm' FROM experiments.experiment WHERE number = $2")
        .bind(Uuid::now_v7())
        .bind(n(&k[2]))
        .execute(fx.test.admin())
        .await
        .unwrap();
    let who = member(5);
    let by = |f: Filter| view(ListView::All, Some(f));
    assert_eq!(
        keys(&fx, who.clone(), by(cond("decision", Op::Eq, text("ship")))).await,
        [&k[0]]
    );
    assert_eq!(
        keys(
            &fx,
            who.clone(),
            by(cond("has_alert", Op::Eq, Value::Bool(true)))
        )
        .await,
        [&k[2]]
    );
    assert_eq!(
        keys(
            &fx,
            who.clone(),
            by(cond("needs_decision", Op::Eq, Value::Bool(true)))
        )
        .await,
        [&k[1], &k[2]]
    );
    let rows = fx
        .service
        .list(&fx.cx(who), view(ListView::All, None))
        .await
        .unwrap()
        .items;
    let decided: &ExperimentSummary = rows.iter().find(|r| r.key == k[0]).unwrap();
    assert_eq!(decided.decision, Some(wrapt_ab_api::DecisionOutcome::Ship));
    assert!(rows.iter().find(|r| r.key == k[2]).unwrap().has_alert);
}

#[tokio::test]
async fn rows_carry_names_and_a_null_result_until_snapshots_exist() {
    let fx = Fx::new().await;
    drafts(&fx, 1).await;
    let rows = fx
        .service
        .list(&fx.cx(member(2)), view(ListView::All, None))
        .await
        .unwrap()
        .items;
    let r = &rows[0];
    assert_eq!(r.key, "AB-1");
    assert_eq!(r.owner.name, "Maya Okafor");
    assert_eq!(r.origin_task.title, "Test annual plan first");
    assert!(r.primary_result.is_none());
    assert_eq!(r.url, "/ab/AB-1");
}

#[tokio::test]
async fn pages_use_keyset_cursors() {
    let fx = Fx::new().await;
    drafts(&fx, 5).await;
    let cx = fx.cx(member(2));
    let mut req = view(ListView::All, None);
    req.query.limit = Limit::new(2).unwrap();
    let first = fx.service.list(&cx, req.clone()).await.unwrap();
    assert_eq!(first.items.len(), 2);
    let mut seen: Vec<String> = first.items.iter().map(|i| i.key.clone()).collect();
    let mut cursor = first.next_cursor;
    while let Some(c) = cursor {
        req.query.cursor = Some(c);
        let page = fx.service.list(&cx, req.clone()).await.unwrap();
        seen.extend(page.items.iter().map(|i| i.key.clone()));
        cursor = page.next_cursor;
    }
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), 5);
}

#[tokio::test]
async fn a_bad_filter_is_an_invalid_query() {
    let fx = Fx::new().await;
    let e = fx
        .service
        .list(
            &fx.cx(member(2)),
            view(ListView::All, Some(cond("nope", Op::Eq, text("x")))),
        )
        .await
        .unwrap_err();
    assert!(matches!(e, wrapt_ab_api::AbError::InvalidQuery(_)), "{e:?}");
}

#[tokio::test]
async fn summary_for_task_lists_its_experiments() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let t1 = fx.task("todo").await;
    let t2 = fx.task("todo").await;
    let a = fx.service.create(&cx, input(&t1)).await.unwrap();
    let b = fx.service.create(&cx, input(&t1)).await.unwrap();
    fx.service.create(&cx, input(&t2)).await.unwrap();
    let got = fx.service.summary_for_task(&cx, &t1).await.unwrap();
    let mut got: Vec<_> = got.into_iter().map(|s| s.key).collect();
    got.sort();
    assert_eq!(got, [a.key, b.key]);
    assert!(fx.service.summary_for_task(&cx, "nonsense").await.is_err());
}

#[tokio::test]
async fn a_guest_sees_only_experiments_shared_with_them() {
    let fx = Fx::new().await;
    let k = drafts(&fx, 3).await;
    sqlx::query("UPDATE experiments.experiment SET visibility = 'restricted', acl_principals = ARRAY[$1::uuid] WHERE number = $2")
        .bind(user(3).to_string())
        .bind(k[1][3..].parse::<i64>().unwrap())
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(
        keys(&fx, guest(3), view(ListView::All, None)).await,
        [&k[1]]
    );
    assert_eq!(
        keys(&fx, member(2), view(ListView::All, None)).await,
        [&k[0], &k[2]]
    );
    assert_eq!(
        keys(&fx, admin(4), view(ListView::All, None)).await,
        [&k[0], &k[2]]
    );
    let t = fx.task("todo").await;
    let mine = fx
        .service
        .create(&fx.cx(member(1)), input(&t))
        .await
        .unwrap();
    sqlx::query("UPDATE experiments.experiment SET visibility = 'restricted', acl_principals = ARRAY[$1::uuid] WHERE number = $2")
        .bind(user(3).to_string())
        .bind(mine.number)
        .execute(fx.test.admin())
        .await
        .unwrap();
    let seen = fx
        .service
        .summary_for_task(&fx.cx(guest(3)), &t)
        .await
        .unwrap();
    assert_eq!(seen.len(), 1);
}

/// Several experiments from one task, written under the real module role, all show in
/// the task's backlinks as `proposed_in`.
#[tokio::test]
async fn two_experiments_from_one_task_both_appear_in_the_tasks_backlinks() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx.task("todo").await;
    let task_id: Uuid =
        sqlx::query_scalar("SELECT id FROM graph.entity WHERE prefix = 'T' AND number = $1")
            .bind(task[2..].parse::<i64>().unwrap())
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    let a = fx.service.create(&cx, input(&task)).await.unwrap();
    let b = fx.service.create(&cx, input(&task)).await.unwrap();
    let mut tx = wrapt_db::Tx::begin(fx.test.db(), wrapt_ab::SCHEMA, &cx)
        .await
        .unwrap();
    let page = fx
        .graph
        .links(
            &mut tx,
            cx.principal(),
            task_id,
            &LinksQuery {
                direction: LinkDirection::In,
                kind: Some("proposed_in".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    let mut got: Vec<String> = page
        .items
        .iter()
        .map(|l| l.other.canonical_ref.to_string())
        .collect();
    got.sort();
    assert_eq!(got, [a.key, b.key]);
}

#[tokio::test]
async fn the_search_provider_finds_by_hypothesis_metric_and_decision_rationale() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx.task("todo").await;
    let mut i = input(&task);
    i.metrics = vec![metric("signup_rate", MetricRole::Primary)];
    let e = fx.service.create(&cx, i).await.unwrap();
    sqlx::query("INSERT INTO experiments.decision (id, experiment_id, outcome, variant_key, rationale, decided_by) VALUES ($1, $2, 'ship', 'B', 'Ship the annual-first layout: signups rose.', $3::uuid)")
        .bind(Uuid::now_v7())
        .bind(e.id.as_uuid())
        .bind(crate::support::SYSTEM)
        .execute(fx.test.admin())
        .await
        .unwrap();
    let provider = wrapt_ab::search_provider(fx.test.db().clone());
    assert_eq!(provider.module(), "ab");
    assert_eq!(provider.prefixes(), ["AB", "FF"]);
    let sys = wrapt_core::Ctx::system("ab.search", fx.clock.clone());
    let docs = provider
        .documents(&sys, e.id.as_uuid())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(docs.reference.to_string(), "AB-1");
    let all: String = docs
        .docs
        .iter()
        .map(|d| format!("{} {}", d.title, d.body))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(all.contains("annual plan is shown first"), "{all}");
    assert!(all.contains("Signup rate"), "{all}");
    assert!(all.contains("Ship the annual-first layout"), "{all}");
    assert!(
        docs.docs
            .iter()
            .all(|d| d.acl == wrapt_search_api::DocAcl::org())
    );
    let ids = provider
        .list_ids(&sys, "experiment", None, 10)
        .await
        .unwrap();
    assert_eq!(ids, [e.id.as_uuid()]);
    // A flag has its own kind.
    let flag = fx.flag(1, "pricing-annual-default").await.unwrap();
    let docs = provider.documents(&sys, flag).await.unwrap().unwrap();
    assert_eq!(docs.reference.to_string(), "FF-1");
    assert!(
        docs.docs[0]
            .keywords
            .contains(&"pricing-annual-default".to_owned())
    );
    let _ = (CreateExperiment::default(), UpdateExperiment::default());
}

/// PF-22: owners are named with one directory lookup, whatever the number of distinct owners.
#[tokio::test]
async fn list_costs_the_same_statements_for_three_and_thirty_owners() {
    let mut counts = Vec::new();
    for owners in [3_u128, 30] {
        let fx = Fx::new().await;
        let made = drafts(&fx, usize::try_from(owners).unwrap()).await;
        // One real person per experiment: copies of a seeded user with their own name.
        sqlx::raw_sql(
            "DO $$ DECLARE r identity.\"user\"; i int; BEGIN \
               FOR i IN 1..30 LOOP \
                 SELECT * INTO r FROM identity.\"user\" WHERE handle = '@user1'; \
                 r.id := gen_random_uuid(); r.email := 'owner' || i || '@wrapt.example'; \
                 r.handle := '@owner' || i; r.display_name := 'Owner ' || i; \
                 INSERT INTO identity.\"user\" SELECT r.*; \
               END LOOP; END $$",
        )
        .execute(fx.test.admin())
        .await
        .unwrap();
        let people: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM identity.\"user\" WHERE handle LIKE '@owner%' ORDER BY handle",
        )
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
        for (key, owner) in made.iter().zip(&people) {
            sqlx::query("UPDATE experiments.experiment SET owner_id = $2 WHERE number = $1")
                .bind(key[3..].parse::<i64>().unwrap())
                .bind(owner)
                .execute(fx.test.admin())
                .await
                .unwrap();
        }
        let cx = fx.cx(member(1));
        let capture = wrapt_testkit::statements::capture();
        let page = fx
            .service
            .list(&cx, view(ListView::All, None))
            .await
            .unwrap();
        let statements = capture.finish();
        assert_eq!(page.items.len(), made.len());
        let mut names: Vec<_> = page.items.iter().map(|i| i.owner.name.clone()).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), made.len(), "{names:?}");
        counts.push((
            statements.len(),
            wrapt_testkit::statements::begin_count(&statements),
        ));
    }
    assert_eq!(counts[0], counts[1], "{counts:?}");
}
