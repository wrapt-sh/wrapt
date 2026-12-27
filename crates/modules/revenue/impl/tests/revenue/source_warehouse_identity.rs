//! The warehouse identity switch (PJ8h T3, ADR-0112 "PJ8h notes"): every storage use of the source
//! key (ClickHouse `source_id`, dictionary rows, archive prefix and AAD, job keys, ledger lookups,
//! erasure) uses the source's immutable `warehouse_id`; the key stays the public, project-local
//! name. Two same-key sources in two projects get the
//! warehouse ids `k` and `k_<uuid hex>`. Needs `WRAPT_TEST_CLICKHOUSE_*` (skipped without it).

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::principal::DataClass;
#[allow(non_upper_case_globals)]
const Revenue: DataClass = DataClass::Revenue;
use wrapt_integrations_api::dto::{ConnectionId, ScopeKind, Status};
use wrapt_integrations_api::sdk::ConnectionInfo;
use wrapt_integrations_api::stripe::StripeObjectKind;
use wrapt_revenue::KeyWrapper;
use wrapt_revenue::dict::{DictTable, enqueue_push};
use wrapt_revenue::raw::SourceRef;
use wrapt_revenue_api::{CustomerQuery, ReadQuery, RevenueReads};

use crate::archive::{CUS, customer, flush, world};
use crate::fetch::{connect, deliver_to, event_of, info, webhook};
use crate::support::{World, member};

const OTHER: &str = "cus_DT7cBoth02";
const OTHER_EMAIL: &str = "bo@other.example";

/// One source of the pair: its row, its public key and its warehouse identity.
pub(crate) struct Src {
    pub id: Uuid,
    pub key: String,
    pub wh: String,
    pub connection: Uuid,
}

async fn project(w: &World, slug: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO projects.project (id, slug, name) VALUES ($1, $2, $2)")
        .bind(id)
        .bind(slug)
        .execute(w.test.admin())
        .await
        .unwrap();
    id
}

async fn row_of(w: &World, id: Uuid) -> Src {
    let (key, wh, connection): (String, String, Uuid) =
        sqlx::query_as("SELECT key, warehouse_id, connection_id FROM revenue.source WHERE id = $1")
            .bind(id)
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    Src {
        id,
        key,
        wh,
        connection,
    }
}

/// A second source with the key of `first` in a new project; the trigger gives it `key_<hex>`.
pub(crate) async fn second_same_key(w: &World, first: &Src, account: &str) -> Src {
    let beta = project(w, "beta").await;
    let id = Uuid::now_v7();
    let connection = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO revenue.source (id, key, label, connection_id, stripe_account_id, api_version, currency,
            reporting_timezone, project_id)
         VALUES ($1, $2, $2, $3, $4, '2024-11-20.acacia', 'usd', 'UTC', $5)",
    )
    .bind(id)
    .bind(&first.key)
    .bind(connection)
    .bind(account)
    .bind(beta)
    .execute(w.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "UPDATE revenue.source SET backfill_started_at = NULL, backfill_not_before = NULL, backfill_replan = '{}' WHERE id = $1",
    )
    .bind(id)
    .execute(w.test.admin())
    .await
    .unwrap();
    w.integrations
        .add_stripe(connection, account, &json!({"account_id": account}));
    row_of(w, id).await
}

/// The connected source (A) and a same-key source in another project (B).
async fn pair(w: &World) -> (Src, Src) {
    connect(w).await;
    let id: Uuid = sqlx::query_scalar("SELECT id FROM revenue.source")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    let a = row_of(w, id).await;
    assert_eq!(a.wh, a.key, "an existing source keeps its key as identity");
    let b = second_same_key(w, &a, "acct_DT7cBeta02").await;
    assert_eq!(b.key, a.key);
    assert_eq!(b.wh, format!("{}_{}", a.key, b.id.simple()));
    (a, b)
}

fn info_of(s: &Src, account: &str) -> ConnectionInfo {
    ConnectionInfo {
        id: ConnectionId::from_uuid(s.connection),
        provider: "stripe".to_owned(),
        scope_kind: ScopeKind::Org,
        external_account_id: account.to_owned(),
        owner_user_id: None,
        status: Status::Active,
        config: json!({}),
        metadata: json!({}),
        granted_scopes: vec![],
    }
}

fn other_customer() -> Value {
    json!({"id": OTHER, "object": "customer", "created": 1_790_000_000,
           "email": OTHER_EMAIL, "name": "Bo Example", "metadata": {}})
}

/// Delivers customer `a_obj` to A and the other customer to B, without running the jobs.
async fn deliver_both(w: &World, a: &Src, b: &Src) {
    w.stripe
        .insert(StripeObjectKind::Customer, crate::archive::customer(1));
    w.stripe
        .insert(StripeObjectKind::Customer, other_customer());
    let ea = event_of(w, "evt_DT7cWhA0001", "customer.updated", &customer(1));
    deliver_to(w, &info(), &ea, webhook("evt_DT7cWhA0001")).await;
    let eb = event_of(w, "evt_DT7cWhB0001", "customer.updated", &other_customer());
    deliver_to(
        w,
        &info_of(b, "acct_DT7cBeta02"),
        &eb,
        webhook("evt_DT7cWhB0001"),
    )
    .await;
    let _ = a;
}

#[tokio::test]
async fn fetch_jobs_raw_rows_and_archive_objects_of_two_same_key_sources_stay_apart() {
    let w = world!("wh_raw");
    let (a, b) = pair(&w).await;
    deliver_both(&w, &a, &b).await;
    // The ordering key of a fetch names the warehouse identity, so two sources never share one.
    let keys: Vec<String> = sqlx::query_scalar(
        "SELECT ordering_key FROM jobs.job WHERE kind = 'revenue.fetch' ORDER BY ordering_key",
    )
    .fetch_all(w.test.admin())
    .await
    .unwrap();
    assert_eq!(keys.len(), 2, "{keys:?}");
    assert!(
        keys.iter()
            .any(|k| k.starts_with(&format!("fetch:{}:", a.wh))),
        "{keys:?}"
    );
    assert!(
        keys.iter()
            .any(|k| k.starts_with(&format!("fetch:{}:", b.wh))),
        "{keys:?}"
    );
    w.run_jobs(true).await;
    // Raw rows: one per source under its own warehouse id.
    let ch = w.ch.as_ref().unwrap();
    let rows = ch
        .strings(&format!(
            "SELECT concat(id, '|', source_id) FROM {}.stripe_customers ORDER BY id",
            ch.raw()
        ))
        .await;
    assert_eq!(
        rows,
        [format!("{CUS}|{}", a.wh), format!("{OTHER}|{}", b.wh)]
    );
    // Archive: one prefix per warehouse id, each holding only its own customer.
    flush(&w).await;
    for (src, customer_id) in [(&a, CUS), (&b, OTHER)] {
        let prefix = format!("stripe/{}/", src.wh);
        let mut found = false;
        for key in w
            .archive
            .keys()
            .into_iter()
            .filter(|k| k.starts_with(&prefix))
        {
            for line in wrapt_revenue::read_object(&w.archive, &key).await.unwrap() {
                assert_eq!(line.customer_id, customer_id, "{key}");
                found = true;
            }
        }
        assert!(found, "nothing archived under {prefix}");
    }
    // The AAD of a sealed line names the warehouse identity.
    let (key_ref, blob): (String, Vec<u8>) = sqlx::query_as(
        "SELECT key_ref, wrapped_key FROM revenue.pii_key WHERE source_id = $1 AND stripe_customer_id = $2",
    )
    .bind(b.id)
    .bind(OTHER)
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    let aad = format!("harness.revenue.pii_key|{}|{OTHER}", b.id).into_bytes();
    let dek = w.keys.unwrap(&key_ref, &blob, &aad).await.unwrap();
    let line = crate::archive::lines(&w, "customers")
        .await
        .into_iter()
        .find(|l| l.customer_id == OTHER)
        .unwrap();
    let line_aad = format!("harness.revenue.pii|{}|{OTHER}|customers|{OTHER}", b.wh).into_bytes();
    let fields = wrapt_revenue::open_fields(&dek, &line_aad, line.pii.as_ref().unwrap()).unwrap();
    assert_eq!(fields["email"], OTHER_EMAIL);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn erasing_a_customer_of_one_source_leaves_the_other_sources_rows_and_objects() {
    use wrapt_privacy_api::{
        EraseMode, LegalHolds, PrivacyCtx, PrivacyHandler, SubjectIdentifiers, SubjectKind,
    };
    let w = world!("wh_erase");
    let (a, b) = pair(&w).await;
    deliver_both(&w, &a, &b).await;
    w.run_jobs(true).await;
    flush(&w).await;
    let objects = |wh: &str| {
        let prefix = format!("stripe/{wh}/");
        w.archive
            .keys()
            .into_iter()
            .filter(|k| k.starts_with(&prefix))
            .count()
    };
    let (a_objects, b_objects) = (objects(&a.wh), objects(&b.wh));
    assert!(a_objects > 0 && b_objects > 0);

    let h = wrapt_revenue::RevenuePrivacy::new(w.deps.clone());
    let pcx = PrivacyCtx::system("revenue", w.clock.clone(), LegalHolds::empty(), None);
    let mut subject = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    subject.stripe_customer_ids = vec![CUS.to_owned()];
    for _ in 0..50 {
        let report = h
            .erase(&pcx, &subject, EraseMode::Pseudonymize)
            .await
            .unwrap();
        if !report.has_pending() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let ch = w.ch.as_ref().unwrap();
    let email_of = |wh: String, id: &'static str| {
        let sql = format!(
            "SELECT email FROM {}.stripe_customers WHERE source_id = '{wh}' AND id = '{id}'",
            ch.raw()
        );
        async move { ch.strings(&sql).await }
    };
    assert!(email_of(a.wh.clone(), CUS).await[0].starts_with("erased:"));
    assert_eq!(email_of(b.wh.clone(), OTHER).await, [OTHER_EMAIL]);
    // B keeps its customer key and its archive objects; A's key is gone.
    let keys: Vec<Uuid> = sqlx::query_scalar("SELECT source_id FROM revenue.pii_key")
        .fetch_all(w.test.admin())
        .await
        .unwrap();
    assert_eq!(keys, [b.id]);
    assert_eq!(objects(&b.wh), b_objects);
    w.test.close().await.unwrap();
}

async fn tx(w: &World) -> wrapt_db::Tx {
    wrapt_db::Tx::begin(&w.deps.db, wrapt_revenue::SCHEMA, &w.system_cx())
        .await
        .unwrap()
}

#[tokio::test]
async fn dictionary_rows_and_their_push_records_use_the_warehouse_id() {
    let w = world!("wh_dict");
    connect(&w).await;
    let id: Uuid = sqlx::query_scalar("SELECT id FROM revenue.source")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    let a = row_of(&w, id).await;
    let b = second_same_key(&w, &a, "acct_DT7cBeta02").await;
    for (src, threshold) in [(&a, 100), (&b, 200)] {
        sqlx::query(
            "INSERT INTO revenue.seat_setting (source_id, seat_metadata_key, unlimited_free_threshold, version)
             VALUES ($1, 'plan_name', $2, 1) ON CONFLICT (source_id) DO UPDATE SET unlimited_free_threshold = $2",
        )
        .bind(src.id)
        .bind(threshold)
        .execute(w.test.admin())
        .await
        .unwrap();
    }
    let mut t = tx(&w).await;
    enqueue_push(&w.deps, &mut t, DictTable::SeatSettings)
        .await
        .unwrap();
    t.commit().await.unwrap();
    wrapt_revenue::dict::push_all(&w.deps).await.unwrap();
    w.run_jobs(false).await;
    let ch = w.ch.as_ref().unwrap();
    let db = ch.dbs.get("revenue_dict").unwrap().to_owned();
    let rows = ch
        .strings(&format!(
            "SELECT concat(source_id, '|', toString(unlimited_free_threshold)) FROM {db}.seat_settings FINAL ORDER BY source_id"
        ))
        .await;
    // The bare key sorts before the suffixed one.
    let want = [format!("{}|100", a.wh), format!("{}|200", b.wh)];
    assert_eq!(rows, want);
    let pushed: Vec<String> = sqlx::query_scalar(
        "SELECT key FROM revenue.dict_pushed WHERE table_name = 'seat_settings' ORDER BY key",
    )
    .fetch_all(w.test.admin())
    .await
    .unwrap();
    assert_eq!(
        pushed,
        want.map(|r| r.split('|').next().unwrap().to_owned())
    );
    // The source to project dictionary is keyed by the warehouse id as well.
    ch.handle
        .client()
        .query_raw(&format!(
            "SYSTEM RELOAD DICTIONARY {db}.source_project_dict"
        ))
        .execute()
        .await
        .unwrap();
    for src in [&a, &b] {
        let project: String =
            sqlx::query_scalar("SELECT project_id::text FROM revenue.source WHERE id = $1")
                .bind(src.id)
                .fetch_one(w.test.admin())
                .await
                .unwrap();
        let got = ch
            .strings(&format!(
                "SELECT toString(dictGetOrDefault('{db}.source_project_dict', 'project_id', '{}', toUUID('00000000-0000-0000-0000-000000000000')))",
                src.wh
            ))
            .await;
        assert_eq!(got, [project], "{}", src.wh);
    }
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn the_drift_fan_out_keys_its_jobs_on_the_warehouse_id() {
    use wrapt_jobs::JobDraft;
    let w = world!("wh_drift");
    let (a, b) = pair(&w).await;
    let mut t = tx(&w).await;
    w.deps
        .jobs
        .get()
        .unwrap()
        .enqueue(
            &mut t,
            JobDraft::new(wrapt_revenue::DRIFT_SWEEP, &json!({})),
        )
        .await
        .unwrap();
    t.commit().await.unwrap();
    w.run_jobs(false).await;
    let keys: Vec<String> = sqlx::query_scalar(
        "SELECT unique_key FROM jobs.job WHERE unique_key LIKE 'drift:%' ORDER BY unique_key",
    )
    .fetch_all(w.test.admin())
    .await
    .unwrap();
    let mut want = [format!("drift:{}", a.wh), format!("drift:{}", b.wh)];
    want.sort();
    assert_eq!(keys, want);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn mapping_reads_raw_rows_by_warehouse_id_and_names_accounts_by_the_key() {
    use crate::mapping::{CUS as MAP, customer as put_customer, nightly};
    let Some(w) = World::with_clickhouse("wh_map").await else {
        return;
    };
    w.gate(true).await;
    // Key, warehouse id and the Analytics namespace (the billing source) all differ.
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO revenue.source (id, key, label, connection_id, stripe_account_id, api_version, currency,
            reporting_timezone, project_id, warehouse_id, workspace_metadata_key)
         VALUES ($1, 'shown', 'shown', $2, 'acct_DT7cWhMap', '2024-11-20.acacia', 'usd', 'UTC',
                 '01930000-0000-7000-8000-00000000de01', 'stored_wh', 'workspace_id')",
    )
    .bind(id)
    .bind(Uuid::now_v7())
    .execute(w.test.admin())
    .await
    .unwrap();
    let src = SourceRef {
        id,
        key: "stored_wh".to_owned(),
    };
    put_customer(&w, &src, MAP, json!({"metadata": {"workspace_id": "ws_7"}})).await;
    nightly(&w).await;
    let link = crate::mapping::current(&w, &src, MAP).await;
    // The account namespace is the source's key (ADR-0075), not its warehouse identity.
    assert_eq!(
        link.as_ref().and_then(|l| l.0.as_deref()),
        Some("shown:ws_7"),
        "{link:?}"
    );
    w.test.close().await.unwrap();
}

/// A source whose key differs from its warehouse identity, over the fixture marts (`demo`).
async fn shown_world(name: &str) -> Option<(World, Uuid)> {
    let (w, source) = crate::reads::world(name).await?;
    sqlx::query("UPDATE revenue.source SET key = 'shown' WHERE id = $1")
        .bind(source)
        .execute(w.test.admin())
        .await
        .unwrap();
    Some((w, source))
}

#[tokio::test]
async fn reads_answer_with_the_public_key_and_a_list_row_opens_as_a_detail() {
    let Some((w, source)) = shown_world("wh_reads").await else {
        return;
    };
    let wh: String = sqlx::query_scalar("SELECT warehouse_id FROM revenue.source WHERE id = $1")
        .bind(source)
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!(wh, "demo");
    sqlx::query(
        "INSERT INTO revenue.customer_link (id, source_id, stripe_customer_id, account_ref, account_method, company_id, company_key, company_method)
         VALUES ($1, $2, 'cus_DT7cRdC', 'acct:wh', 'manual', $3, 'C-9', 'manual')",
    )
    .bind(Uuid::now_v7())
    .bind(source)
    .bind(Uuid::from_u128(9))
    .execute(w.test.admin())
    .await
    .unwrap();
    let s = wrapt_revenue::service(w.deps.clone());
    let cx = w.cx(member(&[Revenue]));
    let list = s
        .customers(
            &cx,
            &CustomerQuery {
                limit: Some(2),
                ..CustomerQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(list.source, "shown");
    assert!(!list.items.is_empty());
    assert!(
        list.items.iter().all(|c| c.customer.source == "shown"),
        "{:?}",
        list.items
            .iter()
            .map(|c| &c.customer.source)
            .collect::<Vec<_>>()
    );
    let chip = list
        .items
        .iter()
        .find(|c| c.customer.customer_id == "cus_DT7cRdC")
        .and_then(|c| c.customer.company.clone())
        .expect("the company chip joins on the warehouse identity");
    assert_eq!(chip.key, "C-9");
    // The list row opens as a detail through the public key; the cursor pages on.
    for item in &list.items {
        let detail = s
            .customer(&cx, &item.customer.source, &item.customer.customer_id)
            .await
            .unwrap();
        assert_eq!(detail.customer.customer.source, "shown");
        assert_eq!(
            detail.customer.customer.customer_id,
            item.customer.customer_id
        );
        assert!(
            detail
                .movements
                .iter()
                .all(|m| m.customer.source == "shown")
        );
    }
    let next = s
        .customers(
            &cx,
            &CustomerQuery {
                limit: Some(2),
                cursor: list.next_cursor.clone(),
                ..CustomerQuery::default()
            },
        )
        .await
        .unwrap();
    assert!(next.items.iter().all(|c| c.customer.source == "shown"));
    assert_ne!(
        next.items.first().map(|c| &c.customer.customer_id),
        list.items.first().map(|c| &c.customer.customer_id)
    );
    // The filter by public key reaches the warehouse rows; the summary names the key.
    let summary = s
        .summary(
            &cx,
            &ReadQuery {
                source: Some("shown".to_owned()),
                ..ReadQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(summary.source, "shown");
    assert!(summary.tiles.mrr_cents > 0);
    for row in summary.top_wins {
        assert_eq!(row.customer.source, "shown");
    }
    w.test.close().await.unwrap();
}
