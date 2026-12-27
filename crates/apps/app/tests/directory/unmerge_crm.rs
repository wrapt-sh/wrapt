//! The CRM's side of undoing a merge (ADR-0126 section 8, OD4 a, plan DR5c part 2): when a
//! Directory merge is undone, the CRM restores the rows its own merge moved, only the ones still
//! in the state the merge left them; what changed, moved or was deleted after the merge stays and
//! is listed. The consumer `crm.directory_unmerged` and the reconciler
//! `crm.directory_unmerged_reconcile` do it, idempotently by the merge record. Needs
//! `WRAPT_TEST_DATABASE_URL`.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_directory::{DirectoryReader, DriftMode};
use wrapt_directory_api::DirectoryReads;
use wrapt_plugins_api::PluginState;
use wrapt_privacy_api::{
    EraseMode, LegalHolds, PrivacyCtx, PrivacyHandler, SubjectIdentifiers, SubjectKind,
};
use wrapt_projects_api::DEFAULT_PROJECT_ID;

use crate::merge::{W, force_state, world};
use crate::merge_plugins::{redeliver, trim_events_past};
use crate::r2_world::id_of;
use crate::support::MAYA;

fn body<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

/// The text of the rows `sql` selects (`$1` the companies, `$2` the people, `$3` the keys),
/// sorted.
async fn lines(
    w: &W,
    sql: &str,
    companies: &[Uuid],
    people: &[Uuid],
    keys: &[String],
) -> Vec<String> {
    let mut rows: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .bind(companies)
        .bind(people)
        .bind(keys)
        .fetch_all(w.t.test.admin())
        .await
        .unwrap();
    rows.sort();
    rows
}

/// Every CRM row of the two records, per table, as sorted text. Versions and update times are
/// left out (an undo bumps them), and so are the timeline items the events of the merge itself
/// wrote (`event:` keys: history, not state).
async fn crm_state(
    w: &W,
    companies: &[Uuid],
    people: &[Uuid],
    keys: &[String],
) -> Vec<Vec<String>> {
    let strip = "- 'version' - 'updated_at' - 'updated_by' - 'updated_via'";
    let queries = [
        format!("SELECT (to_jsonb(c) {strip})::text FROM crm.company c WHERE id = ANY($1)"),
        format!("SELECT (to_jsonb(p) {strip})::text FROM crm.person p WHERE id = ANY($2)"),
        "SELECT to_jsonb(d)::text FROM crm.company_domain d WHERE company_id = ANY($1)".to_owned(),
        "SELECT to_jsonb(e)::text FROM crm.person_email e WHERE person_id = ANY($2)".to_owned(),
        "SELECT to_jsonb(a)::text FROM crm.affiliation a \
         WHERE company_id = ANY($1) OR person_id = ANY($2)"
            .to_owned(),
        format!("SELECT (to_jsonb(a) {strip})::text FROM crm.company_account a WHERE company_id = ANY($1)"),
        "SELECT to_jsonb(f)::text FROM crm.signal_fire f WHERE company_id = ANY($1)".to_owned(),
        format!("SELECT (to_jsonb(t) {strip})::text FROM crm.linked_task t WHERE company_id = ANY($1)"),
        "SELECT to_jsonb(s)::text FROM crm.company_suggestion s WHERE company_id = ANY($1)"
            .to_owned(),
        "SELECT to_jsonb(r)::text FROM crm.revenue_customer r WHERE company_id = ANY($1)"
            .to_owned(),
        "SELECT to_jsonb(f)::text FROM crm.field_source f \
         WHERE entity_id = ANY($1) OR entity_id = ANY($2)"
            .to_owned(),
        format!(
            "SELECT (to_jsonb(t) {strip})::text FROM crm.timeline_item t \
             WHERE (company_id = ANY($1) OR person_id = ANY($2)) AND dedupe_key NOT LIKE 'event:%'"
        ),
        format!("SELECT (to_jsonb(d) {strip})::text FROM crm.deal d WHERE company_id = ANY($1)"),
        format!("SELECT (to_jsonb(t) {strip})::text FROM crm.person_touch t WHERE person_id = ANY($2)"),
        "SELECT concat_ws('|', id, subject_kind, subject_key, target_ref) \
         FROM crm.match_override WHERE target_ref = ANY($3)"
            .to_owned(),
        "SELECT concat_ws('|', id, subject_kind, subject_key, result_ref) \
         FROM crm.match_decision WHERE result_ref = ANY($3)"
            .to_owned(),
        "SELECT concat_ws('|', e.id, e.state, e.title, coalesce(e.merged_into::text, '')) \
         FROM graph.entity e WHERE e.id IN (SELECT id FROM crm.deal WHERE company_id = ANY($1))"
            .to_owned(),
        "SELECT concat_ws('|', l.from_id, l.to_id, l.kind) FROM graph.link l \
         WHERE l.kind = 'deal_of' AND l.from_id IN (SELECT id FROM crm.deal WHERE company_id = ANY($1))"
            .to_owned(),
    ];
    let mut out = Vec::new();
    for sql in &queries {
        out.push(lines(w, sql, companies, people, keys).await);
    }
    out
}

async fn exec(w: &W, sql: &str, binds: &[Uuid]) {
    let mut q = sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()));
    for b in binds {
        q = q.bind(*b);
    }
    q.execute(w.t.test.admin()).await.unwrap();
}

/// Two companies with everything a company merge moves: a deal each in one pipeline (and what
/// hangs on them), a second domain, an account, cooldowns, linked tasks, a suggestion, a revenue
/// customer, an override and a decision that name the loser, timeline items, field sources and
/// contacts (one shared, a primary one each).
struct Companies {
    loser_key: String,
    loser: Uuid,
    survivor_key: String,
    survivor: Uuid,
    loser_deal: (String, Uuid),
    survivor_deal: (String, Uuid),
    pipeline: String,
    people: Vec<Uuid>,
}

async fn companies(w: &W, tag: &str) -> Companies {
    let (loser_key, loser) = w
        .company(&format!("Alpha {tag}"), &format!("alpha-{tag}.example"))
        .await;
    let (survivor_key, survivor) = w
        .company(&format!("Beta {tag}"), &format!("beta-{tag}.example"))
        .await;
    let mut deals = Vec::new();
    for key in [&loser_key, &survivor_key] {
        let deal = w
            .crm
            .create_deal(&w.cx, body(json!({"company": key})))
            .await
            .unwrap();
        let id = id_of(&w.t, &deal.key).await;
        deals.push((deal.key.clone(), id, deal.pipeline.clone()));
    }
    let pipeline = deals[0].2.clone();
    let loser_deal = (deals[0].0.clone(), deals[0].1);
    let survivor_deal = (deals[1].0.clone(), deals[1].1);
    // Contacts: Jonas works at both (the survivor's row has no title), Ada is the survivor's
    // primary contact, Mila the loser's.
    let (jonas_key, jonas) = w
        .person("Jonas Undo", &format!("jonas@{tag}.example"))
        .await;
    for (company, input) in [
        (&survivor_key, json!({"person": jonas_key})),
        (&loser_key, json!({"person": jonas_key, "title": "CTO"})),
        (
            &survivor_key,
            json!({"person": {"full_name": "Ada Undo", "emails": [{"email": format!("ada@{tag}.example")}]},
                   "is_primary_contact": true}),
        ),
        (
            &loser_key,
            json!({"person": {"full_name": "Mila Undo", "emails": [{"email": format!("mila@{tag}.example")}]},
                   "is_primary_contact": true, "title": "Chief Undo Officer"}),
        ),
    ] {
        w.crm
            .add_contact(&w.cx, company, body(input))
            .await
            .unwrap();
    }
    let ada: Uuid = sqlx::query_scalar(
        "SELECT id FROM crm.person WHERE full_name = 'Ada Undo' ORDER BY created_at DESC LIMIT 1",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    let mila: Uuid = sqlx::query_scalar(
        "SELECT id FROM crm.person WHERE full_name = 'Mila Undo' ORDER BY created_at DESC LIMIT 1",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO crm.company_domain (domain, company_id, is_primary, source, project_id) \
         VALUES ($1, $2, false, 'manual', $3)",
    )
    .bind(format!("alpha-{tag}-eu.example"))
    .bind(loser)
    .bind(DEFAULT_PROJECT_ID)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    exec(
        w,
        "INSERT INTO crm.company_account (namespace, account_id, company_id, link_source, status, \
         linked_at, updated_at) VALUES ('quince', 'ws-undo', $1, 'manual', 'linked', now(), now())",
        &[loser],
    )
    .await;
    for (company, when) in [
        (loser, "2026-10-20T00:00:00Z"),
        (survivor, "2026-10-10T00:00:00Z"),
    ] {
        sqlx::query(
            "INSERT INTO crm.signal_fire (rule_key, company_id, last_fired_at) \
             VALUES ('web_buying_signal', $1, $2::timestamptz)",
        )
        .bind(company)
        .bind(when)
        .execute(w.t.test.admin())
        .await
        .unwrap();
    }
    exec(
        w,
        "INSERT INTO crm.signal_fire (rule_key, company_id, last_fired_at) \
         VALUES ('ab_decision', $1, '2026-10-01T00:00:00Z')",
        &[loser],
    )
    .await;
    for (task, company, deal) in [
        (Uuid::now_v7(), loser, loser_deal.1),
        (Uuid::now_v7(), survivor, survivor_deal.1),
    ] {
        exec(
            w,
            "INSERT INTO crm.linked_task (task_id, task_key, company_id, deal_id, via, status, \
             task_version, set_at, updated_at) \
             VALUES ($1, 'T-77', $2, $3, 'source', 'todo', 1, now(), now())",
            &[task, company, deal],
        )
        .await;
    }
    sqlx::query(
        "INSERT INTO crm.company_suggestion (domain, derived_name, state, created_at, company_id) \
         VALUES ($1, 'Suggested', 'added', now(), $2)",
    )
    .bind(format!("suggested-{tag}.example"))
    .bind(loser)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    exec(
        w,
        "INSERT INTO crm.revenue_customer (source_id, customer_ref, company_id, source_label, \
         currency, mrr_cents, status, as_of) \
         VALUES ('quince', 'cus_undo', $1, 'Quince', 'USD', 45000, 'paying', now())",
        &[loser],
    )
    .await;
    sqlx::query(
        "INSERT INTO crm.match_override (id, subject_kind, subject_key, target_ref, created_by) \
         VALUES ($1, 'domain', $2, $3, $4)",
    )
    .bind(Uuid::now_v7())
    .bind(format!("override-{tag}.example"))
    .bind(&loser_key)
    .bind(MAYA.as_uuid())
    .execute(w.t.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO crm.match_decision (id, subject_kind, subject_key, caller, result_ref, rule, at) \
         VALUES ($1, 'domain', $2, 'user', $3, 'domain', now())",
    )
    .bind(Uuid::now_v7())
    .bind(format!("override-{tag}.example"))
    .bind(&loser_key)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    // Timeline items: keys that embed the company id (one the survivor has a twin of), one on
    // each deal, and one that carries a deal and company key in its payload.
    for (company, day) in [
        (loser, "2026-10-20"),
        (loser, "2026-10-21"),
        (survivor, "2026-10-21"),
    ] {
        sqlx::query(
            "INSERT INTO crm.timeline_item (id, company_id, occurred_at, kind, source_module, \
             visibility_ref, visibility_entity_id, dedupe_key, payload, updated_at) \
             VALUES ($1, $2, $3::timestamptz, 'web.day', 'web', $4, $2, $5, \
                     '{\"pageviews\": 3, \"people\": 1}', now())",
        )
        .bind(Uuid::now_v7())
        .bind(company)
        .bind(format!("{day}T00:00:00Z"))
        .bind(if company == loser {
            &loser_key
        } else {
            &survivor_key
        })
        .bind(format!("web.day:{company}:{day}"))
        .execute(w.t.test.admin())
        .await
        .unwrap();
    }
    for (company, deal, key, company_key) in [
        (loser, &loser_deal, "loser-note", &loser_key),
        (survivor, &survivor_deal, "survivor-note", &survivor_key),
    ] {
        sqlx::query(
            "INSERT INTO crm.timeline_item (id, company_id, deal_id, occurred_at, kind, \
             source_module, subject_ref, visibility_ref, visibility_entity_id, dedupe_key, \
             payload, updated_at) \
             VALUES ($1, $2, $3, now(), 'note.attached', 'notes', $4, $4, $3, $5, \
                     jsonb_build_object('deal', $4::text, 'company', $6::text), now())",
        )
        .bind(Uuid::now_v7())
        .bind(company)
        .bind(deal.1)
        .bind(&deal.0)
        .bind(format!("note:{key}:{tag}"))
        .bind(company_key)
        .execute(w.t.test.admin())
        .await
        .unwrap();
    }
    for (entity, key, source) in [
        (loser, "website", "user"),
        (loser, "source", "import"),
        (survivor, "website", "user"),
    ] {
        sqlx::query(
            "INSERT INTO crm.field_source (entity_id, field_key, source_kind, applied_at, applied_by) \
             VALUES ($1, $2, $3, now(), \
                     jsonb_build_object('type', 'user', 'user_id', $4::text))",
        )
        .bind(entity)
        .bind(key)
        .bind(source)
        .bind(MAYA.as_uuid().to_string())
        .execute(w.t.test.admin())
        .await
        .unwrap();
    }
    sqlx::query("UPDATE crm.company SET website = 'https://alpha.example', source = 'Conference' WHERE id = $1")
        .bind(loser)
        .execute(w.t.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE crm.company SET website = 'https://beta.example' WHERE id = $1")
        .bind(survivor)
        .execute(w.t.test.admin())
        .await
        .unwrap();
    w.drain().await;
    Companies {
        loser_key,
        loser,
        survivor_key,
        survivor,
        loser_deal,
        survivor_deal,
        pipeline,
        people: vec![jonas, ada, mila],
    }
}

impl Companies {
    fn keys(&self) -> Vec<String> {
        vec![self.loser_key.clone(), self.survivor_key.clone()]
    }

    async fn state(&self, w: &W) -> Vec<Vec<String>> {
        crm_state(w, &[self.loser, self.survivor], &self.people, &self.keys()).await
    }
}

async fn company_record(w: &W, loser: Uuid) -> Uuid {
    sqlx::query_scalar("SELECT id FROM crm.merge_record WHERE entity = 'company' AND from_id = $1")
        .bind(loser)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap()
}

async fn undo_result(w: &W, record: Uuid) -> Value {
    sqlx::query_scalar("SELECT undo_result FROM crm.merge_record WHERE id = $1")
        .bind(record)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap()
}

fn kept(result: &Value, table: &str, id: Option<Uuid>, reason: &str) -> bool {
    result["kept"].as_array().is_some_and(|list| {
        list.iter().any(|k| {
            k["table"] == table
                && k["reason"] == reason
                && id.is_none_or(|id| k["id"] == json!(id.to_string()))
        })
    })
}

/// How many rows of the Directory differ from the CRM's. The fixtures write some columns with
/// plain SQL, so a few differ from the start; an undo must not add to them.
async fn drift(w: &W) -> u64 {
    wrapt_app::modules::directory::drift_checker(&w.t.app.platform)
        .check(&w.cx, DriftMode::Full)
        .await
        .unwrap()
        .drift
}

async fn undone(w: &W, record: Uuid) -> bool {
    w.count(&format!(
        "SELECT count(*) FROM crm.merge_record WHERE id = '{record}' AND undone_at IS NOT NULL"
    ))
    .await
        == 1
}

async fn company_versions(w: &W, ids: &[Uuid]) -> i64 {
    sqlx::query_scalar::<_, i64>("SELECT sum(version)::bigint FROM crm.company WHERE id = ANY($1)")
        .bind(ids)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap()
}

async fn moved_text(w: &W, record: Uuid) -> String {
    sqlx::query_scalar::<_, String>("SELECT moved::text FROM crm.merge_record WHERE id = $1")
        .bind(record)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap()
}

fn company_merge(c: &Companies) -> Value {
    json!({
        "into": c.survivor_key,
        "fields": {"website": "loser", "source": "loser"},
        // The loser's deal wins the pipeline: the survivor's deal is the one folded.
        "deal_survivors": [{"pipeline": c.pipeline, "deal": c.loser_deal.0}],
    })
}

/// A company merge started through the CRM endpoint, undone through the Directory: every CRM row
/// of both records is as before, and the deal keys resolve as before.
#[tokio::test]
async fn unmerge_round_trip_crm() {
    let w = world().await;
    let c = companies(&w, "rt").await;
    let before = c.state(&w).await;
    let drift_before = drift(&w).await;

    w.crm
        .merge_company(&w.admin, &c.loser_key, body(company_merge(&c)), None)
        .await
        .unwrap();
    w.drain().await;
    let merged = c.state(&w).await;
    assert_ne!(merged, before, "the merge changed the rows");
    let record = company_record(&w, c.loser).await;
    let moved: Value = sqlx::query_scalar("SELECT moved FROM crm.merge_record WHERE id = $1")
        .bind(record)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(moved["format"], json!(2), "{moved}");
    assert!(moved["deal_graph"].as_array().is_some_and(|d| d.len() == 1));
    assert!(moved["before"].is_object() && moved["after"].is_object());

    w.merges().unmerge(&w.admin, record).await.unwrap();
    let report = w.drain().await;
    assert_eq!(report.handled["crm.directory_unmerged"], 1, "{report:?}");
    assert!(report.parked.values().all(|n| *n == 0), "{report:?}");
    assert_eq!(c.state(&w).await, before);
    assert!(undone(&w, record).await);
    assert!(
        drift(&w).await <= drift_before,
        "the undo leaves no new difference between the Directory's copy and the CRM's"
    );
    let result = undo_result(&w, record).await;
    assert!(
        result["kept"].as_array().is_some_and(Vec::is_empty),
        "{result}"
    );
    // Both deals are open again, in their own companies, and both keys resolve.
    for (key, company) in [(&c.loser_deal.0, c.loser), (&c.survivor_deal.0, c.survivor)] {
        let deal = w.crm.deal(&w.cx, key).await.unwrap();
        assert_eq!(deal.key, *key);
        assert_eq!(id_of(&w.t, &deal.company.key).await, company);
    }
    assert_eq!(w.events("crm.company.merged").await, 1);
}

/// A person merge through the CRM endpoint (emails, touches, affiliations, timeline items, field
/// sources, a chosen name), undone through the Directory.
#[tokio::test]
async fn unmerge_round_trip_crm_person() {
    let w = world().await;
    let (loser_key, loser) = w.person("Lena Undo", "lena@undo-people.example").await;
    let (survivor_key, survivor) = w.person("Sam Undo", "sam@undo-people.example").await;
    let (x_key, x) = w.company("Xeno Undo", "xeno-undo.example").await;
    let (y_key, y) = w.company("Yarrow Undo", "yarrow-undo.example").await;
    for (company, input) in [
        (
            &x_key,
            json!({"person": survivor_key, "is_primary_contact": true}),
        ),
        (&x_key, json!({"person": loser_key, "title": "CTO"})),
        (
            &y_key,
            json!({"person": loser_key, "is_primary_contact": true}),
        ),
    ] {
        w.crm
            .add_contact(&w.cx, company, body(input))
            .await
            .unwrap();
    }
    sqlx::query(
        "INSERT INTO crm.person_email (email, match_key, person_id, is_primary, source, project_id) \
         VALUES ('lena.work@undo-people.example', 'lena.work@undo-people.example', $1, false, \
                 'manual', $2)",
    )
    .bind(loser)
    .bind(DEFAULT_PROJECT_ID)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    sqlx::query("UPDATE crm.person SET phone = '+1 555 0100', title = 'Founder' WHERE id = $1")
        .bind(loser)
        .execute(w.t.test.admin())
        .await
        .unwrap();
    for (person, channel) in [(loser, "Paid Search"), (survivor, "Referral")] {
        sqlx::query(
            "INSERT INTO crm.person_touch (person_id, first_touch, last_touch, self_reported) \
             VALUES ($1, $2, $2, $3)",
        )
        .bind(person)
        .bind(json!({"channel": channel, "at": "2026-01-02T00:00:00Z"}))
        .bind(format!("heard from {channel}"))
        .execute(w.t.test.admin())
        .await
        .unwrap();
    }
    for (person, key, company) in [(loser, &loser_key, x), (survivor, &survivor_key, x)] {
        sqlx::query(
            "INSERT INTO crm.timeline_item (id, company_id, person_id, occurred_at, kind, \
             source_module, subject_ref, visibility_ref, visibility_entity_id, dedupe_key, \
             payload, updated_at) \
             VALUES ($1, $2, $3, now(), 'meeting.held', 'meetings', $4, $4, $3, $5, \
                     jsonb_build_object('person', $4::text), now())",
        )
        .bind(Uuid::now_v7())
        .bind(company)
        .bind(person)
        .bind(key)
        .bind(format!("meeting:{person}"))
        .execute(w.t.test.admin())
        .await
        .unwrap();
    }
    for (entity, field) in [(loser, "title"), (loser, "phone"), (survivor, "title")] {
        sqlx::query(
            "INSERT INTO crm.field_source (entity_id, field_key, source_kind, applied_at, applied_by) \
             VALUES ($1, $2, 'user', now(), \
                     jsonb_build_object('type', 'user', 'user_id', $3::text))",
        )
        .bind(entity)
        .bind(field)
        .bind(MAYA.as_uuid().to_string())
        .execute(w.t.test.admin())
        .await
        .unwrap();
    }
    w.drain().await;
    let keys = vec![loser_key.clone(), survivor_key.clone()];
    let before = crm_state(&w, &[x, y], &[loser, survivor], &keys).await;
    let drift_before = drift(&w).await;

    w.crm
        .merge_person(
            &w.admin,
            &loser_key,
            body(json!({"into": survivor_key, "fields": {"full_name": "loser"}})),
            None,
        )
        .await
        .unwrap();
    w.drain().await;
    assert_ne!(
        crm_state(&w, &[x, y], &[loser, survivor], &keys).await,
        before,
        "the merge changed the rows"
    );
    let record: Uuid =
        sqlx::query_scalar("SELECT id FROM crm.merge_record WHERE entity = 'person'")
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    w.merges().unmerge(&w.admin, record).await.unwrap();
    let report = w.drain().await;
    assert_eq!(report.handled["crm.directory_unmerged"], 1, "{report:?}");
    assert_eq!(
        crm_state(&w, &[x, y], &[loser, survivor], &keys).await,
        before
    );
    assert!(undone(&w, record).await);
    assert!(
        drift(&w).await <= drift_before,
        "the undo leaves no new difference between the Directory's copy and the CRM's"
    );
    let result = undo_result(&w, record).await;
    assert!(
        result["kept"].as_array().is_some_and(Vec::is_empty),
        "{result}"
    );
}

/// A merge the Directory started (applied by `crm.directory_merged` with the default rules),
/// then undone: the same round trip.
#[tokio::test]
async fn unmerge_round_trip_crm_directory_started() {
    let w = world().await;
    let c = companies(&w, "ds").await;
    let before = c.state(&w).await;
    let drift_before = drift(&w).await;
    let done = w
        .merges()
        .merge_organization(&w.admin, c.loser, c.survivor)
        .await
        .unwrap();
    let report = w.drain().await;
    assert_eq!(report.handled["crm.directory_merged"], 1, "{report:?}");
    assert_ne!(c.state(&w).await, before, "the consumer moved the rows");
    assert_eq!(company_record(&w, c.loser).await, done.merge_record);

    w.merges()
        .unmerge(&w.admin, done.merge_record)
        .await
        .unwrap();
    let report = w.drain().await;
    assert_eq!(report.handled["crm.directory_unmerged"], 1, "{report:?}");
    assert_eq!(c.state(&w).await, before);
    assert!(undone(&w, done.merge_record).await);
    assert!(
        drift(&w).await <= drift_before,
        "the undo leaves no new difference between the Directory's copy and the CRM's"
    );
    let result = undo_result(&w, done.merge_record).await;
    assert!(
        result["kept"].as_array().is_some_and(Vec::is_empty),
        "{result}"
    );
}

/// A moved deal moved to another company after the merge, and a survivor field edited after the
/// merge, keep their newer state; everything else is restored; the two are listed.
#[tokio::test]
async fn crm_undo_keeps_edit_made_after_merge() {
    let w = world().await;
    let c = companies(&w, "ed").await;
    let (_, other) = w.company("Gamma Edit", "gamma-edit.example").await;
    let before = c.state(&w).await;
    w.crm
        .merge_company(&w.admin, &c.loser_key, body(company_merge(&c)), None)
        .await
        .unwrap();
    w.drain().await;
    let record = company_record(&w, c.loser).await;
    // After the merge: the loser's deal (it won its pipeline and moved to the survivor) goes to a
    // third company, and the survivor's website is edited.
    exec(
        &w,
        "UPDATE crm.deal SET company_id = $2 WHERE id = $1",
        &[c.loser_deal.1, other],
    )
    .await;
    sqlx::query("UPDATE crm.company SET website = 'https://edited.example' WHERE id = $1")
        .bind(c.survivor)
        .execute(w.t.test.admin())
        .await
        .unwrap();

    w.merges().unmerge(&w.admin, record).await.unwrap();
    w.drain().await;
    let deal_company: Uuid = sqlx::query_scalar("SELECT company_id FROM crm.deal WHERE id = $1")
        .bind(c.loser_deal.1)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(deal_company, other, "the deal stays where it was moved");
    let website: String = sqlx::query_scalar("SELECT website FROM crm.company WHERE id = $1")
        .bind(c.survivor)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(website, "https://edited.example", "the edit stays");
    let result = undo_result(&w, record).await;
    assert!(
        kept(&result, "deal", Some(c.loser_deal.1), "changed_after_merge"),
        "{result}"
    );
    assert!(
        kept(&result, "company", Some(c.survivor), "changed_after_merge")
            && result["kept"]
                .as_array()
                .unwrap()
                .iter()
                .any(|k| k["field"] == "website"),
        "{result}"
    );
    assert!(
        !result.to_string().contains("edited.example"),
        "ids only: {result}"
    );
    // The loser is a live company again, with its own domain and primary contact, and the
    // survivor's other rows are as before.
    let status: String = sqlx::query_scalar("SELECT status FROM crm.company WHERE id = $1")
        .bind(c.loser)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(status, "active");
    let mut after = c.state(&w).await;
    // Leave the two kept rows out of the comparison: the deal and the survivor row.
    for (i, rows) in after.iter_mut().enumerate() {
        if i == 0 || i == 12 || i == 16 || i == 17 {
            continue;
        }
        assert_eq!(*rows, before[i], "table {i}");
    }
    assert!(undone(&w, record).await);
}

/// A moved row deleted after the merge is not brought back and is listed; the rest is restored.
#[tokio::test]
async fn crm_undo_keeps_row_deleted_after_merge() {
    let w = world().await;
    let c = companies(&w, "dl").await;
    let before = c.state(&w).await;
    w.crm
        .merge_company(&w.admin, &c.loser_key, body(company_merge(&c)), None)
        .await
        .unwrap();
    w.drain().await;
    let record = company_record(&w, c.loser).await;
    let domain = "alpha-dl-eu.example";
    let timeline: Uuid = sqlx::query_scalar(
        "SELECT id FROM crm.timeline_item WHERE dedupe_key LIKE $1 AND company_id = $2",
    )
    .bind(format!("web.day:%{}:2026-10-20", c.survivor))
    .bind(c.survivor)
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    sqlx::query("DELETE FROM crm.company_domain WHERE domain = $1")
        .bind(domain)
        .execute(w.t.test.admin())
        .await
        .unwrap();
    exec(
        &w,
        "DELETE FROM crm.timeline_item WHERE id = $1",
        &[timeline],
    )
    .await;

    w.merges().unmerge(&w.admin, record).await.unwrap();
    w.drain().await;
    assert_eq!(
        w.count(&format!(
            "SELECT count(*) FROM crm.company_domain WHERE domain = '{domain}'"
        ))
        .await,
        0,
        "the deleted domain stays deleted"
    );
    assert_eq!(
        w.count(&format!(
            "SELECT count(*) FROM crm.timeline_item WHERE id = '{timeline}'"
        ))
        .await,
        0
    );
    let result = undo_result(&w, record).await;
    assert!(
        kept(&result, "company_domain", None, "deleted_after_merge")
            && kept(
                &result,
                "timeline_item",
                Some(timeline),
                "deleted_after_merge"
            ),
        "{result}"
    );
    let after = c.state(&w).await;
    for (i, rows) in after.iter().enumerate() {
        // The domain (2) and timeline (11) tables differ by exactly the deleted rows.
        if i == 2 || i == 11 {
            assert!(rows.len() < before[i].len(), "table {i}");
            continue;
        }
        assert_eq!(*rows, before[i], "table {i}");
    }
}

/// The CRM is off through the undo and the events are trimmed past its cursor: when it is
/// enabled again the reconciler restores.
#[tokio::test]
async fn crm_unmerge_after_events_expired() {
    let w = world().await;
    let c = companies(&w, "ex").await;
    let before = c.state(&w).await;
    w.crm
        .merge_company(&w.admin, &c.loser_key, body(company_merge(&c)), None)
        .await
        .unwrap();
    w.drain().await;
    let record = company_record(&w, c.loser).await;
    force_state(&w.t, "crm", PluginState::Disabled).await;
    w.merges().unmerge(&w.admin, record).await.unwrap();
    let report = w.drain().await;
    assert_eq!(report.handled["crm.directory_unmerged"], 0, "{report:?}");
    trim_events_past(&w, "crm.directory_unmerged").await;
    assert_eq!(
        w.events("directory.organization.unmerged").await,
        0,
        "trimmed"
    );

    force_state(&w.t, "crm", PluginState::Enabled).await;
    let p = &w.t.app.platform;
    wrapt_app::modules::crm::request_directory_unmerged(p, p.clock.now())
        .await
        .unwrap();
    assert_eq!(
        w.count("SELECT count(*) FROM jobs.job WHERE kind = 'crm.directory_unmerged_reconcile'")
            .await,
        1,
        "the enable step queues a reconciliation"
    );
    assert!(!undone(&w, record).await);
    let progress = wrapt_app::modules::crm::directory_unmerged(p)
        .run(&w.cx, 0)
        .await
        .unwrap();
    assert_eq!(progress.applied, 1, "{progress:?}");
    assert_eq!(c.state(&w).await, before);
    assert!(undone(&w, record).await);
    let again = wrapt_app::modules::crm::directory_unmerged(p)
        .run(&w.cx, 0)
        .await
        .unwrap();
    assert_eq!(again.applied, 0, "{again:?}");
}

/// The event delivered again and the reconciler after it restore once: the same state, the same
/// versions, no second event.
#[tokio::test]
async fn crm_unmerge_is_idempotent() {
    let w = world().await;
    let c = companies(&w, "id").await;
    let before = c.state(&w).await;
    w.crm
        .merge_company(&w.admin, &c.loser_key, body(company_merge(&c)), None)
        .await
        .unwrap();
    w.drain().await;
    let record = company_record(&w, c.loser).await;
    w.merges().unmerge(&w.admin, record).await.unwrap();
    w.drain().await;
    let version = company_versions(&w, &[c.loser, c.survivor]).await;
    let updated = w.events("crm.company.updated").await;
    let result = undo_result(&w, record).await;

    redeliver(&w, "crm.directory_unmerged", "crm").await;
    let report = w.drain().await;
    assert_eq!(report.handled["crm.directory_unmerged"], 1, "{report:?}");
    let p = &w.t.app.platform;
    let progress = wrapt_app::modules::crm::directory_unmerged(p)
        .run(&w.cx, 0)
        .await
        .unwrap();
    assert_eq!(progress.applied, 0, "{progress:?}");

    assert_eq!(c.state(&w).await, before);
    assert_eq!(company_versions(&w, &[c.loser, c.survivor]).await, version);
    assert_eq!(w.events("crm.company.updated").await, updated);
    assert_eq!(undo_result(&w, record).await, result);
}

/// The CRM is off through the merge and its undo: when it comes back, the consumer and the
/// reconciler apply nothing (the record is undone), and no merge record is written.
#[tokio::test]
async fn crm_merge_consumer_skips_an_undone_merge() {
    let w = world().await;
    let (_, a) = w.company("Alpha Skip", "alpha-skip.example").await;
    let (_, b) = w.company("Beta Skip", "beta-skip.example").await;
    w.drain().await;
    force_state(&w.t, "crm", PluginState::Disabled).await;
    let done = w.merges().merge_organization(&w.admin, a, b).await.unwrap();
    w.merges()
        .unmerge(&w.admin, done.merge_record)
        .await
        .unwrap();
    w.drain().await;

    let reads = DirectoryReader::new(w.t.app.platform.db.clone());
    let merges = reads.merges_since(&w.cx, None, 10).await.unwrap();
    assert!(merges.iter().all(|m| m.undone_at.is_some()), "{merges:?}");
    assert!(
        reads
            .merge_undone(&w.cx, done.merge_record)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        reads
            .merge_undone(&w.cx, Uuid::now_v7())
            .await
            .unwrap()
            .is_none()
    );

    force_state(&w.t, "crm", PluginState::Enabled).await;
    let report = w.drain().await;
    assert!(report.parked.values().all(|n| *n == 0), "{report:?}");
    let p = &w.t.app.platform;
    let progress = wrapt_app::modules::crm::directory_merged(p)
        .run(&w.cx, 0)
        .await
        .unwrap();
    assert_eq!(progress.applied, 0, "{progress:?}");
    assert_eq!(w.count("SELECT count(*) FROM crm.merge_record").await, 0);
    assert_eq!(
        w.count(&format!(
            "SELECT count(*) FROM crm.company WHERE id IN ('{a}', '{b}') AND status = 'merged'"
        ))
        .await,
        0,
        "nothing moved"
    );
    assert_eq!(w.events("crm.company.merged").await, 0);
}

/// An erasure of a person the merge record mentions removes them from the undo data too: the
/// person's affiliation rows in `moved.before` and `moved.after`, with their titles.
#[tokio::test]
async fn crm_erasure_clears_the_undo_data() {
    let w = world().await;
    let c = companies(&w, "er").await;
    w.crm
        .merge_company(&w.admin, &c.loser_key, body(company_merge(&c)), None)
        .await
        .unwrap();
    w.drain().await;
    let record = company_record(&w, c.loser).await;
    let mila = c.people[2];
    let moved = moved_text(&w, record).await;
    assert!(
        moved.contains("Chief Undo Officer") && moved.contains(&mila.to_string()),
        "the before-image holds the title: {moved}"
    );

    let handler =
        wrapt_crm::CrmPrivacyHandler::new(wrapt_app::modules::crm::privacy(&w.t.app.platform))
            .with_person_trash_days(30);
    let pcx = PrivacyCtx::system("crm", w.t.clock.clone(), LegalHolds::default(), None);
    let mut subject = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    subject.emails = vec!["mila@er.example".to_owned()];
    handler
        .erase(&pcx, &subject, EraseMode::Delete)
        .await
        .unwrap();
    let moved = moved_text(&w, record).await;
    assert!(
        !moved.contains("Chief Undo Officer") && !moved.contains(&mila.to_string()),
        "no trace of the erased person in the undo data: {moved}"
    );
    let snapshot: String =
        sqlx::query_scalar("SELECT snapshot::text FROM crm.merge_record WHERE id = $1")
            .bind(record)
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert!(!snapshot.contains("Chief Undo Officer"), "{snapshot}");
    // The undo still runs on what is left.
    w.merges().unmerge(&w.admin, record).await.unwrap();
    w.drain().await;
    assert!(undone(&w, record).await);
}

/// A record written before the undo data existed (no `format`): what its id lists allow comes
/// back (the loser, its domain, its deal, its contact), the folded deal stays merged and the rows
/// nothing can reverse are listed.
#[tokio::test]
async fn crm_undo_of_an_old_record_restores_what_its_id_lists_allow() {
    let w = world().await;
    let c = companies(&w, "ol").await;
    w.crm
        .merge_company(&w.admin, &c.loser_key, body(company_merge(&c)), None)
        .await
        .unwrap();
    w.drain().await;
    let record = company_record(&w, c.loser).await;
    sqlx::query(
        "UPDATE crm.merge_record SET moved = moved - 'format' - 'before' - 'after' - 'deal_graph' \
         WHERE id = $1",
    )
    .bind(record)
    .execute(w.t.test.admin())
    .await
    .unwrap();

    w.merges().unmerge(&w.admin, record).await.unwrap();
    w.drain().await;
    let company_of = |sql: &'static str, id: Uuid| {
        let pool = w.t.test.admin().clone();
        async move {
            sqlx::query_scalar::<_, Uuid>(sql)
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };
    assert_eq!(
        w.count(&format!(
            "SELECT count(*) FROM crm.company WHERE id = '{}' AND status = 'active'",
            c.loser
        ))
        .await,
        1,
        "the loser is live again"
    );
    assert_eq!(
        company_of(
            "SELECT company_id FROM crm.company_domain WHERE domain = 'alpha-ol-eu.example' AND $1 = $1",
            c.loser
        )
        .await,
        c.loser,
        "the domain went back"
    );
    assert_eq!(
        company_of(
            "SELECT company_id FROM crm.deal WHERE id = $1",
            c.loser_deal.1
        )
        .await,
        c.loser,
        "the deal went back"
    );
    let folded: String = sqlx::query_scalar("SELECT status FROM crm.deal WHERE id = $1")
        .bind(c.survivor_deal.1)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(
        folded, "merged",
        "a folded deal stays merged without its trail"
    );
    let result = undo_result(&w, record).await;
    assert!(
        kept(&result, "deal", Some(c.survivor_deal.1), "no_graph_trail"),
        "{result}"
    );
    assert!(
        kept(&result, "signal_fire", None, "no_before_image"),
        "{result}"
    );
    assert!(
        result["kept"]
            .as_array()
            .unwrap()
            .iter()
            .any(|k| k["field"] == "website" && k["reason"] == "no_before_image"),
        "{result}"
    );
    assert!(undone(&w, record).await);
}

/// Whether a backend of this database waits on a lock (a row lock, here), polled for up to ten
/// seconds.
async fn lock_waiter(w: &W) -> bool {
    for _ in 0..200 {
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity \
             WHERE datname = current_database() AND wait_event_type = 'Lock'",
        )
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
        if n > 0 {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    false
}

/// The CRM's merge consumer passes its "not undone" check and then waits on a row lock; the
/// Directory undo commits meanwhile and the CRM's unmerge consumer runs. The undo wins: the merge
/// and the undo of one record are serialized, and the merge re-checks under that lock, so the
/// loser is never mirrored back to `merged`.
#[tokio::test]
async fn crm_undo_wins_over_a_delayed_merge() {
    let w = world().await;
    let (_, survivor) = w.person("Sam Survivor", "sam@race.example").await;
    let (_, loser) = w.person("Lena Loser", "lena@race.example").await;
    w.drain().await;
    let done = w
        .merges()
        .merge_person(&w.admin, loser, survivor)
        .await
        .unwrap();

    // A row lock the CRM's merge apply needs, held from a separate connection.
    let mut hold = w.t.test.admin().begin().await.unwrap();
    sqlx::query("SELECT id FROM crm.person WHERE id = $1 FOR UPDATE")
        .bind(survivor)
        .execute(&mut *hold)
        .await
        .unwrap();

    let merging = async { w.drain().await };
    let undoing = async {
        assert!(
            lock_waiter(&w).await,
            "the CRM merge never reached the lock"
        );
        w.merges()
            .unmerge(&w.admin, done.merge_record)
            .await
            .unwrap();
        // Only the CRM's unmerge consumer: a full drain would queue behind the merge consumer.
        let unmerging = async {
            wrapt_testkit::events::replay(
                &w.t.app.platform.events,
                w.t.test.db(),
                "crm.directory_unmerged",
            )
            .await
            .unwrap()
        };
        let releasing = async {
            // Long enough for an unserialized undo consumer to run to its end.
            tokio::time::sleep(std::time::Duration::from_millis(1_500)).await;
            hold.commit().await.unwrap();
        };
        tokio::join!(unmerging, releasing);
    };
    Box::pin(tokio::time::timeout(
        std::time::Duration::from_secs(90),
        async { tokio::join!(merging, undoing) },
    ))
    .await
    .expect("the merge and the undo finished");
    w.drain().await;

    let crm: String = sqlx::query_scalar("SELECT status FROM crm.person WHERE id = $1")
        .bind(loser)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_ne!(crm, "merged", "the CRM loser");
    let directory: String = sqlx::query_scalar("SELECT status FROM directory.person WHERE id = $1")
        .bind(loser)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(directory, "active", "the Directory loser");
}
