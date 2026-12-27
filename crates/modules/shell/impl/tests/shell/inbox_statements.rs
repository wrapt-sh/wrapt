//! The Inbox read paths cost a constant number of statements and a narrow plan (performance
//! plan PF-01): counts are one statement, a list is one statement whatever the inbox holds, no
//! plan sorts wide inbox columns or hashes a scan of `graph.entity`, and the results equal the
//! results of the earlier statements (kept below as literal SQL).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use serde_json::Value;
use sqlx::{AssertSqlSafe, PgPool, Postgres, QueryBuilder, Row};
use support::explain::{explain_generic, unbounded_sort_outputs};
use support::http::Api;
use support::{Fx, principal, user};
use uuid::Uuid;
use wrapt_core::principal::{DataClass, Principal, PrincipalKind, Role, ScopeSet};
use wrapt_core::time::ManualClock;
use wrapt_testkit::statements::capture;

const TABS: [&str; 6] = [
    "all",
    "needs_action",
    "mentions",
    "review",
    "done",
    "snoozed",
];

/// Bulk-seeds `n` items for user 1 (about 10% done or resolved, 10% snoozed, a third in groups,
/// every 11th an overflow item) about five kinds of subject: none, public, restricted to user 3
/// (hidden from user 1), restricted to user 1, deleted, and a revenue-class one (hidden without
/// the class). Folded occurrences hang off every 4th item.
async fn seed_items(fx: &Fx, n: i32) {
    let public = fx.entity("pub").await;
    let hidden = fx.restricted_entity("hidden", &[user(3)]).await;
    let mine = fx.restricted_entity("mine", &[user(1)]).await;
    let gone = fx.entity("gone").await;
    fx.delete_entity(&gone).await;
    let classed = fx
        .entity_in(
            "classed",
            "tasks",
            wrapt_events::Visibility::Org,
            &[],
            Some(DataClass::Revenue),
        )
        .await;
    let subjects: Vec<Option<Uuid>> = vec![
        None,
        Some(public.id),
        Some(hidden.id),
        Some(mine.id),
        Some(gone.id),
        Some(classed.id),
    ];
    let admin = fx.test.admin();
    sqlx::query(
        "INSERT INTO shell.inbox_item (id, recipient_id, type_id, class, severity, subject_ref, \
         subject_id, actor, title, body_md, group_key, primary_action, lifecycle, state, \
         snoozed_until, seen_at, due_at, overflow, created_at, updated_at) \
         SELECT gen_random_uuid(), $1, 'tasks.assigned', \
           (ARRAY['assignment','mention','review_request','action_item','decision_due','alert'])[1 + g % 6], \
           (ARRAY['info','warn','bad'])[1 + g % 3], \
           CASE WHEN ($2::uuid[])[1 + g % 6] IS NULL THEN NULL ELSE 'tx:s' END, \
           ($2::uuid[])[1 + g % 6], '{\"type\":\"system\"}'::jsonb, 'Item ' || g, \
           repeat('body ', 40), \
           CASE WHEN g % 3 = 0 THEN 'grp' || (g % 5) ELSE NULL END, 'open', 'event', \
           CASE WHEN g % 10 = 0 THEN 'done' WHEN g % 10 = 1 THEN 'resolved' \
                WHEN g % 10 = 2 THEN 'snoozed' ELSE 'open' END, \
           CASE WHEN g % 10 = 2 THEN now() + (g || ' minutes')::interval END, \
           CASE WHEN g % 4 = 0 THEN now() END, \
           CASE WHEN g % 5 = 0 THEN now() + (g || ' hours')::interval END, \
           (g % 11 = 0 AND g % 10 > 2), \
           now() - (g || ' minutes')::interval, now() - ((g % 97) || ' minutes')::interval \
         FROM generate_series(1, $3) g",
    )
    .bind(user(1).as_uuid())
    .bind(&subjects)
    .bind(n)
    .execute(admin)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO shell.inbox_occurrence (event_id, recipient_id, type_id, subject_id, item_id, \
         folded) \
         SELECT gen_random_uuid(), recipient_id, type_id, \
           ($2::uuid[])[1 + (row_number() OVER ())::int % 6], id, true \
         FROM shell.inbox_item WHERE recipient_id = $1 AND (extract(epoch FROM created_at)::bigint / 60) % 4 = 0",
    )
    .bind(user(1).as_uuid())
    .bind(&subjects)
    .execute(admin)
    .await
    .unwrap();
    sqlx::raw_sql("ANALYZE shell.inbox_item")
        .execute(admin)
        .await
        .unwrap();
    sqlx::raw_sql("ANALYZE shell.inbox_occurrence")
        .execute(admin)
        .await
        .unwrap();
}

fn scoped(scopes: &[&str]) -> Principal {
    let set: ScopeSet = scopes.iter().map(|s| s.parse().unwrap()).collect();
    Principal::new(user(1), Role::Member, PrincipalKind::Pat).with_scopes(set)
}

/// The tokens of `support::http` and the principals they stand for.
fn callers() -> Vec<(&'static str, Principal)> {
    let mut full = principal(1);
    full.kind = PrincipalKind::Pat;
    vec![
        ("u1", full),
        ("u1-read", scoped(&["inbox:read"])),
        (
            "u1-narrow",
            scoped(&["inbox:read", "inbox:write", "tasks:read"]),
        ),
    ]
}

/// The statements of `f`, without transaction control.
async fn statements_of<F, Fut>(f: F) -> Vec<String>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let cap = capture();
    f().await;
    cap.finish()
        .into_iter()
        .filter(|s| {
            let t = s.trim().trim_end_matches(';').trim();
            !(t.eq_ignore_ascii_case("COMMIT")
                || t.eq_ignore_ascii_case("ROLLBACK")
                || t.eq_ignore_ascii_case("BEGIN"))
        })
        .collect()
}

fn api(fx: &Fx) -> Api {
    let clock: Arc<ManualClock> = fx.clock.clone();
    Api::new(fx.deps.clone(), clock)
}

#[tokio::test]
async fn inbox_counts_is_one_statement() {
    let fx = Fx::new().await;
    seed_items(&fx, 300).await;
    let api = api(&fx);
    api.counts("u1").await;
    let stmts = statements_of(|| async {
        let r = api.counts("u1").await;
        assert_eq!(r.status, 200);
    })
    .await;
    assert_eq!(stmts.len(), 1, "{stmts:#?}");
}

#[tokio::test]
async fn the_list_statement_count_does_not_grow_with_the_inbox() {
    let mut seen = Vec::new();
    for n in [10, 1000] {
        let fx = Fx::new().await;
        seed_items(&fx, n).await;
        let api = api(&fx);
        // the first request opens its connection; measure warm
        api.list("u1", "tab=all&limit=1").await;
        let mut counts = Vec::new();
        for tab in TABS {
            let stmts = statements_of(|| async {
                let r = api.list("u1", &format!("tab={tab}&limit=20")).await;
                assert_eq!(r.status, 200);
            })
            .await;
            counts.push(stmts.len());
        }
        seen.push(counts);
    }
    assert_eq!(seen[0], seen[1], "per tab, with 10 and 1,000 items");
    assert!(seen[1].iter().all(|n| *n == 1), "{seen:?}");
}

fn assert_narrow(plan: &str, what: &str) {
    for out in unbounded_sort_outputs(plan) {
        for wide in ["body_md", "title", "actor"] {
            assert!(
                !out.contains(wide),
                "{what}: a Sort carries the wide column `{wide}`:\n{plan}"
            );
        }
    }
    assert!(
        !plan.contains("hashed SubPlan"),
        "{what}: a hashed SubPlan:\n{plan}"
    );
    // the lines of every `SubPlan n` / `InitPlan n` block: those indented deeper than its header
    let lines: Vec<&str> = plan.lines().collect();
    let indent = |l: &str| l.len() - l.trim_start().len();
    for (i, header) in lines.iter().enumerate() {
        let t = header.trim_start();
        if t.starts_with("SubPlan ") || t.starts_with("InitPlan ") {
            let block = lines[i + 1..]
                .iter()
                .take_while(|l| indent(l) > indent(header));
            for l in block {
                assert!(
                    !l.contains("Seq Scan on graph.entity"),
                    "{what}: `{t}` scans graph.entity:\n{plan}"
                );
                // the overflow rule is one set built once, not a probe per open item
                // (an `InitPlan` runs once; only a `SubPlan` is a probe per row)
                assert!(
                    !t.starts_with("SubPlan ") || !l.contains("inbox_occurrence"),
                    "{what}: `{t}` probes inbox_occurrence per row:\n{plan}"
                );
            }
        }
    }
}

#[tokio::test]
async fn the_counts_and_list_plans_are_narrow() {
    let fx = Fx::new().await;
    seed_items(&fx, 3000).await;
    // a graph the size of a real one, so a scan of it per subplan is not the cheap choice
    sqlx::raw_sql(
        "INSERT INTO graph.entity (id, external_key, module, entity_type, title, visibility, \
         acl_principals, data_class, state) \
         SELECT gen_random_uuid(), 'tx:bulk' || g, 'tasks', 'thing', 'Bulk', 'org', '{}', NULL, \
         'active' FROM generate_series(1, 30000) g",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    sqlx::raw_sql("ANALYZE graph.entity")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let api = api(&fx);
    api.counts("u1").await;
    let counts = statements_of(|| async {
        api.counts("u1").await;
    })
    .await;
    let mut conn = fx.test.admin().acquire().await.unwrap();
    let plan = explain_generic(&mut conn, &counts[0]).await;
    assert_narrow(&plan, "counts");
    for tab in ["all", "needs_action", "done"] {
        let list = statements_of(|| async {
            api.list("u1", &format!("tab={tab}&limit=20")).await;
        })
        .await;
        let plan = explain_generic(&mut conn, &list[0]).await;
        assert_narrow(&plan, &format!("list {tab}"));
    }
}

// ----------------------------------------------------------------- the earlier statements

fn old_visible(qb: &mut QueryBuilder<Postgres>, p: &Principal) {
    qb.push("i.recipient_id = ");
    qb.push_bind(p.user_id.as_uuid());
    qb.push(" AND (i.subject_id IS NULL OR ");
    wrapt_graph::sql::push_readable(qb, p, "i.subject_id").unwrap();
    qb.push(
        ") AND (NOT i.overflow OR EXISTS (SELECT 1 FROM shell.inbox_occurrence ov \
         WHERE ov.item_id = i.id AND ov.folded AND (ov.subject_id IS NULL OR ",
    );
    wrapt_graph::sql::push_readable(qb, p, "ov.subject_id").unwrap();
    qb.push(")))");
}

fn old_filter(tab: &str) -> &'static str {
    match tab {
        "all" => "i.state = 'open'",
        "needs_action" => {
            "i.state = 'open' AND i.class IN ('review_request', 'action_item', 'decision_due', 'alert')"
        }
        "mentions" => "i.state = 'open' AND i.class IN ('assignment', 'mention')",
        "review" => "i.state = 'open' AND i.class = 'review_request'",
        "done" => "i.state IN ('done', 'resolved')",
        _ => "i.state = 'snoozed'",
    }
}

fn old_view(qb: &mut QueryBuilder<Postgres>, p: &Principal, tab: &str) {
    let collapse = !matches!(tab, "done" | "snoozed");
    let partition = if collapse {
        "COALESCE(i.group_key, i.id::text)"
    } else {
        "i.id::text"
    };
    qb.push(format!(
        "WITH v AS (SELECT i.id, i.recipient_id, i.group_key, i.severity, i.due_at, i.created_at, \
         i.updated_at, i.snoozed_until, i.seen_at, \
         row_number() OVER (PARTITION BY {partition} ORDER BY i.created_at DESC, i.id DESC) AS rn, \
         count(*) OVER (PARTITION BY {partition}) AS group_count \
         FROM shell.inbox_item i WHERE "
    ));
    old_visible(qb, p);
    qb.push(" AND ");
    qb.push(old_filter(tab));
    qb.push(") ");
}

async fn old_counts(pool: &PgPool, p: &Principal) -> Vec<i64> {
    let mut out = Vec::new();
    for (tab, unseen) in TABS.iter().map(|t| (*t, false)).chain([("all", true)]) {
        let mut qb = QueryBuilder::<Postgres>::new("");
        old_view(&mut qb, p, tab);
        qb.push("SELECT count(*) FROM v WHERE v.rn = 1");
        if unseen {
            qb.push(" AND v.seen_at IS NULL");
        }
        out.push(
            qb.build_query_scalar::<i64>()
                .fetch_one(pool)
                .await
                .unwrap(),
        );
    }
    out
}

/// `(id, group_count, folded_count)` of the whole tab, in the tab's order.
async fn old_list(pool: &PgPool, p: &Principal, tab: &str) -> Vec<(String, i64, i64)> {
    let collapse = !matches!(tab, "done" | "snoozed");
    let order = match tab {
        "needs_action" => {
            "(CASE v.severity WHEN 'bad' THEN 0 WHEN 'warn' THEN 1 ELSE 2 END), \
             (v.due_at IS NULL)::int, COALESCE(v.due_at, 'epoch'::timestamptz), \
             v.created_at DESC, v.id DESC"
        }
        "done" => "v.updated_at DESC, v.id DESC",
        "snoozed" => "COALESCE(v.snoozed_until, 'epoch'::timestamptz), v.id",
        _ => "v.created_at DESC, v.id DESC",
    };
    let mut qb = QueryBuilder::<Postgres>::new("");
    old_view(&mut qb, p, tab);
    qb.push("SELECT v.id, v.group_count, (SELECT count(*) FROM shell.inbox_occurrence o WHERE o.folded AND (o.item_id = v.id");
    if collapse {
        qb.push(
            " OR (v.group_key IS NOT NULL AND o.item_id IN (SELECT g.id FROM shell.inbox_item g \
             WHERE g.recipient_id = v.recipient_id AND g.group_key = v.group_key \
             AND g.state = 'open'))",
        );
    }
    qb.push(") AND (o.subject_id IS NULL OR ");
    wrapt_graph::sql::push_readable(&mut qb, p, "o.subject_id").unwrap();
    qb.push(")) AS folded_count FROM v WHERE v.rn = 1 ORDER BY ");
    qb.push(order);
    qb.build()
        .fetch_all(pool)
        .await
        .unwrap()
        .iter()
        .map(|r| {
            (
                r.get::<Uuid, _>(0).to_string(),
                r.get::<i64, _>(1),
                r.get::<i64, _>(2),
            )
        })
        .collect()
}

async fn new_list(api: &Api, token: &str, tab: &str) -> Vec<(String, i64, i64)> {
    let mut out = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let q = match &cursor {
            Some(c) => format!("tab={tab}&limit=17&cursor={c}"),
            None => format!("tab={tab}&limit=17"),
        };
        let r = api.list(token, &q).await;
        assert_eq!(r.status, 200, "{}", r.body);
        for i in r.body["items"].as_array().unwrap() {
            out.push((
                i["id"].as_str().unwrap().to_owned(),
                i["group_count"].as_i64().unwrap(),
                i["folded_count"].as_i64().unwrap(),
            ));
        }
        match r.body["next_cursor"].as_str() {
            Some(c) => cursor = Some(c.to_owned()),
            None => return out,
        }
    }
}

#[tokio::test]
async fn counts_and_lists_equal_the_earlier_statements_for_each_caller() {
    let fx = Fx::new().await;
    seed_items(&fx, 400).await;
    let api = api(&fx);
    let pool = fx.test.admin();
    let mut nonempty = 0;
    let mut sizes = Vec::new();
    for (token, p) in callers() {
        let r = api.counts(token).await;
        assert_eq!(r.status, 200);
        let new: Vec<i64> = [
            "all",
            "needs_action",
            "mentions",
            "review",
            "done",
            "snoozed",
            "unread",
        ]
        .iter()
        .map(|f| r.body[*f].as_i64().unwrap())
        .collect();
        assert_eq!(new, old_counts(pool, &p).await, "counts for {token}");
        sizes.push(new[0]);
        for tab in TABS {
            let old = old_list(pool, &p, tab).await;
            let got = new_list(&api, token, tab).await;
            assert_eq!(got, old, "list {tab} for {token}");
            nonempty += usize::from(!old.is_empty());
        }
        let _: Value = r.body;
    }
    // not vacuous: tabs have rows, and the callers differ (a scoped token sees fewer subjects)
    assert!(nonempty >= 12, "{nonempty}");
    assert!(sizes[0] > sizes[1], "{sizes:?}");
    let _ = AssertSqlSafe("");
}
