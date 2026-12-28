//! A13: the conformance vectors of DT1 and DT9 replayed through the edge (plan DT3 D7, D9, D10,
//! D12).
//!
//! Every message of `sdks/conformance/vectors/web/*.json` and `server/*.json` goes through the
//! pipeline and the batcher (with a capturing sink) under a fixture snapshot and documentation
//! addresses; the stored rows must equal `tests/goldens/<kind>-<vector>.json`. Regenerate the
//! goldens with `UPDATE_GOLDENS=1` and review the diff by hand against D7, D9, D10 and D12.
//!
//! The exposure scenarios of DT9 are inserted through the real ClickHouse sink into a database
//! with DT2's migrations and read back from `experiment_exposures` (skipped without
//! `WRAPT_TEST_CLICKHOUSE_*`, failing under `CI`).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stderr)]

use crate::support;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};
use support::fixtures::{ANON, NAMESPACE, PROPERTY_ID, UA, pipeline, snapshot};
use support::sinks::FakeStore;
use support::vectors;
use uuid::Uuid;
use wrapt_analytics_api::{CollectSnapshot, ConsentMode};
use wrapt_analytics_clickhouse::SCHEMA;
use wrapt_analytics_ingest::ids;
use wrapt_clickhouse::migrate::{Migration, SchemaSpec, run};
use wrapt_clickhouse::testing::TestClickHouse;
use wrapt_collect::batch::{BrowserAdmission, Ingestor, Rows, SealedBatch, ServerAck};
use wrapt_collect::clock::Clock;
use wrapt_collect::config::BatchConfig;
use wrapt_collect::cookies::RequestCookies;
use wrapt_collect::pipeline::{Endpoint, Outcome, RequestContext};
use wrapt_collect::sinks::clickhouse::ClickHouseSink;
use wrapt_collect::sinks::{EventSink, SinkError, Table};

const BROWSER_IP: &str = "198.51.100.7";
const SERVER_IP: &str = "203.0.113.5";

// ---------------------------------------------------------------------------------------------
// A sink that keeps what it was given

#[derive(Default)]
struct Capture {
    tables: Mutex<BTreeMap<&'static str, Vec<Value>>>,
    batch_ids: Mutex<BTreeSet<Uuid>>,
}

#[async_trait]
impl EventSink for Capture {
    async fn insert(&self, table: Table, batch: &SealedBatch) -> Result<(), SinkError> {
        let rows: Vec<Value> = match table {
            Table::Events => to_values(&batch.rows.events),
            Table::ConsentRecords => to_values(&batch.rows.consent_records),
            Table::IdentifyPiiQueue => to_values(&batch.rows.identify_rows),
            Table::ForwardContext => to_values(&batch.rows.forward_rows),
        };
        self.tables
            .lock()
            .unwrap()
            .entry(table.name())
            .or_default()
            .extend(rows);
        self.batch_ids.lock().unwrap().insert(batch.id);
        Ok(())
    }
}

fn to_values<T: serde::Serialize>(rows: &[T]) -> Vec<Value> {
    rows.iter()
        .map(|r| serde_json::to_value(r).unwrap())
        .collect()
}

fn rows_values(rows: &Rows) -> BTreeMap<&'static str, Vec<Value>> {
    BTreeMap::from([
        ("events", to_values(&rows.events)),
        ("consent_records", to_values(&rows.consent_records)),
        ("identify_pii_queue", to_values(&rows.identify_rows)),
        ("forward_context", to_values(&rows.forward_rows)),
    ])
}

// ---------------------------------------------------------------------------------------------
// One request through the pipeline and the batcher

struct Request<'a> {
    endpoint: Endpoint,
    snapshot: &'a CollectSnapshot,
    cookies: String,
    ip: &'static str,
    ua: &'static str,
    received_at: Timestamp,
}

struct Replayed {
    outcome_summary: Value,
    /// What the pipeline produced, serialised.
    produced: BTreeMap<&'static str, Vec<Value>>,
    /// What reached the sink.
    stored: BTreeMap<&'static str, Vec<Value>>,
    batch_ids: BTreeSet<Uuid>,
    issued_id: Option<String>,
    issued_sid: Option<String>,
}

fn cookie_value(cookie: &wrapt_collect::cookies::SetCookie) -> String {
    cookie.value.clone()
}

async fn replay(request: &Request<'_>, messages: Vec<Value>) -> Replayed {
    let cookies = RequestCookies::parse(&request.cookies);
    let ctx = RequestContext {
        endpoint: request.endpoint,
        property: &request.snapshot.properties[0],
        snapshot: request.snapshot,
        client_ip: Some(request.ip.parse().unwrap()),
        hint_ip: None,
        user_agent: request.ua,
        cookies: &cookies,
        country_header: None,
        region_header: None,
        received_at: request.received_at,
        sent_at: Some(request.received_at),
        batch_id: Uuid::from_u128(0xBA7C),
    };
    let mut outcome: Outcome = pipeline(false).process(&ctx, messages);
    let rejected: Vec<Value> = outcome
        .rejected
        .iter()
        .map(|r| json!({"index": r.index, "messageId": r.message_id, "reason": r.reason.as_str()}))
        .collect();
    let dropped: BTreeMap<String, u64> = outcome
        .dropped
        .iter()
        .map(|(k, v)| (k.as_str().to_owned(), *v))
        .collect();
    let set_cookies: Vec<&str> = [outcome.set_id.as_ref(), outcome.set_sid.as_ref()]
        .into_iter()
        .flatten()
        .map(|c| c.name)
        .collect();
    let summary = json!({
        "received": outcome.received,
        "accepted": outcome.accepted(),
        "rejected": rejected,
        "dropped": dropped,
        "set_cookies": set_cookies,
        "pii_redactions": outcome.pii_redactions.clone(),
    });
    let issued_id = outcome.set_id.as_ref().map(cookie_value);
    let issued_sid = outcome.set_sid.as_ref().map(cookie_value);
    let rows = Rows::from_outcome(&mut outcome);
    let produced = rows_values(&rows);

    let sink = Arc::new(Capture::default());
    let ingestor = Ingestor::start(
        BatchConfig::default(),
        "vectors",
        Clock::starting_at(request.received_at),
        sink.clone(),
        Arc::new(FakeStore::default()),
    );
    match request.endpoint {
        Endpoint::Server => assert_eq!(ingestor.submit_server(rows).await, ServerAck::Durable),
        Endpoint::Browser => assert_eq!(ingestor.submit_browser(rows), BrowserAdmission::Accepted),
    }
    // The batcher seals the open batch on shutdown.
    ingestor.shutdown().await;
    let mut stored: BTreeMap<&'static str, Vec<Value>> = BTreeMap::new();
    for table in [
        "events",
        "consent_records",
        "identify_pii_queue",
        "forward_context",
    ] {
        stored.insert(
            table,
            sink.tables
                .lock()
                .unwrap()
                .get(table)
                .cloned()
                .unwrap_or_default(),
        );
    }
    let batch_ids = sink.batch_ids.lock().unwrap().clone();
    Replayed {
        outcome_summary: summary,
        produced,
        stored,
        batch_ids,
        issued_id,
        issued_sid,
    }
}

// ---------------------------------------------------------------------------------------------
// Goldens

fn goldens_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/goldens")
}

fn update_goldens() -> bool {
    std::env::var("UPDATE_GOLDENS").is_ok_and(|v| v == "1")
}

fn check_golden(name: &str, actual: &Value) {
    let path = goldens_dir().join(format!("{name}.json"));
    let text = format!("{}\n", serde_json::to_string_pretty(actual).unwrap());
    if update_goldens() {
        std::fs::create_dir_all(goldens_dir()).unwrap();
        std::fs::write(&path, text).unwrap();
        return;
    }
    let expected = std::fs::read_to_string(&path).unwrap_or_else(|_| {
        panic!(
            "no golden for {name}: run with UPDATE_GOLDENS=1 and review {}",
            path.display()
        )
    });
    assert_eq!(
        expected,
        text,
        "the stored rows of {name} differ from {}",
        path.display()
    );
}

/// Replaces what changes from run to run (the batch id the batcher stamps, the identifier and
/// session the edge issues) with fixed markers; checks the person id of an issued identifier is
/// the UUIDv5 of it.
fn normalise(value: &mut Value, replay: &Replayed) {
    let issued_person = replay
        .issued_id
        .as_deref()
        .map(|id| ids::person_id_for_anonymous(NAMESPACE, id).to_string());
    let issued_sid = replay
        .issued_sid
        .as_deref()
        .map(|v| v.split('.').next().unwrap_or(v).to_owned());
    walk(
        value,
        replay,
        issued_person.as_deref(),
        issued_sid.as_deref(),
    );
}

fn walk(value: &mut Value, replay: &Replayed, person: Option<&str>, sid: Option<&str>) {
    match value {
        Value::Object(map) => {
            for (key, child) in map.iter_mut() {
                if key == "batch_id" {
                    *child = json!("<batch_id>");
                    continue;
                }
                walk(child, replay, person, sid);
            }
        }
        Value::Array(items) => {
            for item in items {
                walk(item, replay, person, sid);
            }
        }
        Value::String(text) => {
            if replay.issued_id.as_deref() == Some(text.as_str()) {
                *text = "<issued _hx_id>".to_owned();
            } else if person == Some(text.as_str()) {
                *text = "<person of the issued _hx_id>".to_owned();
            } else if sid == Some(text.as_str()) {
                *text = "<issued _hx_sid>".to_owned();
            }
        }
        _ => {}
    }
}

fn golden_document(kind: &str, name: &str, context: &Value, replayed: &Replayed) -> Value {
    // The batcher stamps its own batch id on every row.
    assert_eq!(replayed.batch_ids.len(), 1, "{kind}/{name}: one batch");
    let mut stored = json!(replayed.stored);
    let mut produced = json!(replayed.produced);
    // The batcher changes nothing but `batch_id`: the rows the pipeline produced reach the sink.
    let strip = |v: &mut Value| {
        fn clear(v: &mut Value) {
            match v {
                Value::Object(m) => {
                    m.remove("batch_id");
                    m.values_mut().for_each(clear);
                }
                Value::Array(a) => a.iter_mut().for_each(clear),
                _ => {}
            }
        }
        clear(v);
    };
    let mut check_stored = stored.clone();
    strip(&mut check_stored);
    strip(&mut produced);
    assert_eq!(
        check_stored, produced,
        "{kind}/{name}: the batcher altered rows"
    );
    normalise(&mut stored, replayed);
    let mut summary = replayed.outcome_summary.clone();
    normalise(&mut summary, replayed);
    json!({
        "vector": format!("{kind}/{name}"),
        "request": context,
        "result": summary,
        "stored_rows": stored,
    })
}

// ---------------------------------------------------------------------------------------------
// Vectors

fn max_timestamp(messages: &[Value]) -> Timestamp {
    messages
        .iter()
        .filter_map(|m| m["timestamp"].as_str())
        .filter_map(|t| t.parse::<Timestamp>().ok())
        .max()
        .unwrap_or_else(|| "2026-10-27T10:00:00Z".parse().unwrap())
}

fn web_snapshot(vector: &Value) -> CollectSnapshot {
    let mut snap = snapshot();
    let policy = &mut snap.properties[0].consent_policy;
    let mode = vector["policy"]["mode"].as_str().unwrap();
    policy.version = u32::try_from(vector["policy"]["version"].as_u64().unwrap()).unwrap();
    policy.default_mode = ConsentMode::Full;
    policy.modes = BTreeMap::from([("US".to_owned(), ConsentMode::parse(mode).unwrap())]);
    snap
}

/// The cookies the browser holds when it sends the vector's batch: the vector's own, and the
/// `_hx_consent` mirror the tracker writes when `consent()` is called (percent-encoded, as in
/// `encodeConsentCookie`).
fn cookie_header(vector: &Value) -> String {
    let mut cookies: Vec<String> = vector["page"]["cookies"]
        .as_object()
        .map(|c| {
            c.iter()
                .map(|(k, v)| format!("{k}={}", v.as_str().unwrap()))
                .collect()
        })
        .unwrap_or_default();
    let choice = vector["calls"]
        .as_array()
        .into_iter()
        .flatten()
        .rfind(|c| c["method"] == "consent")
        .map(|c| c["args"][0].clone());
    if let Some(choice) = choice {
        let mut parts: Vec<String> = [
            ("analytics", "a"),
            ("ad_storage", "as"),
            ("ad_user_data", "aud"),
            ("ad_personalization", "ap"),
        ]
        .iter()
        .filter_map(|(key, short)| {
            choice[*key]
                .as_bool()
                .map(|v| format!("{short}={}", u8::from(v)))
        })
        .collect();
        parts.push(format!("v={}", vector["policy"]["version"]));
        cookies.push(format!(
            "_hx_consent={}",
            parts.join(";").replace('=', "%3D").replace(';', "%3B")
        ));
    }
    cookies.join("; ")
}

/// The messages of a vector with `anonymousId` matchers resolved to a UUIDv7.
fn messages_of(vector: &Value) -> Vec<Value> {
    vectors::messages(vector)
}

#[tokio::test(start_paused = true)]
async fn the_web_vectors_produce_their_stored_row_goldens() {
    let all = vectors::load("web");
    assert!(all.len() >= 4);
    for (name, vector) in all {
        let messages = messages_of(&vector);
        let snap = web_snapshot(&vector);
        let request = Request {
            endpoint: Endpoint::Browser,
            snapshot: &snap,
            cookies: cookie_header(&vector),
            ip: BROWSER_IP,
            ua: UA,
            received_at: max_timestamp(&messages)
                .checked_add(SignedDuration::from_secs(1))
                .unwrap(),
        };
        let replayed = replay(&request, messages).await;
        let context = json!({
            "endpoint": "browser",
            "region": "US-CA (198.51.100.7), mode from the vector's policy",
            "policy": vector["policy"],
            "cookies": request.cookies,
        });
        check_golden(
            &format!("web-{name}"),
            &golden_document("web", &name, &context, &replayed),
        );
    }
}

#[tokio::test(start_paused = true)]
async fn the_server_vectors_produce_their_stored_row_goldens() {
    let all = vectors::load("server");
    assert!(all.len() >= 10);
    let snap = snapshot();
    for (name, vector) in all {
        let messages = messages_of(&vector);
        let request = Request {
            endpoint: Endpoint::Server,
            snapshot: &snap,
            cookies: String::new(),
            ip: SERVER_IP,
            ua: "node",
            received_at: max_timestamp(&messages)
                .checked_add(SignedDuration::from_secs(1))
                .unwrap(),
        };
        let replayed = replay(&request, messages).await;
        let context = json!({"endpoint": "server"});
        check_golden(
            &format!("server-{name}"),
            &golden_document("server", &name, &context, &replayed),
        );
    }
}

#[test]
fn there_is_a_golden_for_every_vector_and_no_stale_one() {
    let mut expected: BTreeSet<String> = BTreeSet::new();
    for kind in ["web", "server"] {
        for (name, _) in vectors::load(kind) {
            expected.insert(format!("{kind}-{name}.json"));
        }
    }
    let present: BTreeSet<String> = std::fs::read_dir(goldens_dir())
        .map(|dir| {
            dir.map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    if update_goldens() {
        return;
    }
    assert_eq!(expected, present);
}

#[test]
fn the_web_goldens_hold_the_decisions_of_d9_d10_and_d12() {
    // Hand-checked facts, kept independent of the golden files' exact text.
    let read = |name: &str| -> Value {
        serde_json::from_slice(&std::fs::read(goldens_dir().join(name)).unwrap()).unwrap()
    };
    // D9 `full` + D10: the visitor id from the cookie, `not_required` consent, session issued.
    let pageview = read("web-pageview-on-load.json");
    let event = &pageview["stored_rows"]["events"][0];
    assert_eq!(event["event"], "$pageview");
    assert_eq!(event["anonymous_id"], ANON);
    assert_eq!(
        event["person_id"],
        ids::person_id_for_anonymous(NAMESPACE, ANON).to_string()
    );
    assert_eq!(event["property_id"], PROPERTY_ID);
    assert_eq!(event["consent_analytics"], 3, "not_required");
    assert_eq!(event["id_mode"], 1, "cookie");
    assert_eq!(event["country"], "US");
    assert_eq!(event["host"], "www.shop.example");
    assert_eq!(event["path"], "/pricing");
    // D9 consent_required: the grant is a consent record only, the event after it is stored.
    let grant = read("web-consent-grant-required.json");
    assert_eq!(
        grant["stored_rows"]["consent_records"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(grant["stored_rows"]["events"].as_array().unwrap().len(), 1);
    assert_eq!(grant["stored_rows"]["events"][0]["event"], "after_consent");
    assert_eq!(
        grant["stored_rows"]["events"][0]["consent_analytics"], 1,
        "granted"
    );
    assert!(
        grant["stored_rows"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["event"] != "$consent")
    );
    // D10: the mirror cookie `a=1` lets the edge issue an id for the granted event.
    let after = &grant["stored_rows"]["events"][0];
    assert_eq!(after["anonymous_id"], "<issued _hx_id>");
    assert_eq!(after["person_id"], "<person of the issued _hx_id>");
    assert_eq!(after["id_mode"], 1, "cookie");
    assert_eq!(grant["result"]["set_cookies"], json!(["_hx_id", "_hx_sid"]));
    // D7: a group of another type than `account` is not the account.
    let other = read("server-group-other-type.json");
    assert_eq!(other["stored_rows"]["events"][0]["account_id"], "");
    let account = read("server-group-then-track.json");
    assert_eq!(account["stored_rows"]["events"][0]["account_id"], "acme");
    // D12: identify traits are a PII row, never part of the event's properties.
    let identify = read("web-identify-then-track.json");
    assert_eq!(
        identify["stored_rows"]["identify_pii_queue"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(
        !identify["stored_rows"]["events"]
            .to_string()
            .contains("jane@acme.example")
    );
}

// ---------------------------------------------------------------------------------------------
// DT9's exposure scenarios through DT2's materialized view

fn scenario_messages(scenario: &Value) -> Vec<Value> {
    let identity = &scenario["identity"];
    let mut out = Vec::new();
    for (i, exposure) in scenario["expect"]["exposures"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .enumerate()
    {
        let mut properties = exposure;
        for (key, fill) in [
            ("sdk", "flags-node"),
            ("sdk_version", "1.0.0"),
            ("source", "server"),
        ] {
            if matches!(properties[key].as_str(), Some("<any>" | "<runtime>")) {
                properties[key] = json!(fill);
            }
        }
        let mut message = json!({
            "type": "track",
            "event": "experiment_exposure",
            "messageId": support::fixtures::msg_id(u32::try_from(i + 1).unwrap()),
            "timestamp": format!("2026-10-27T09:59:{:02}Z", i + 1),
            "properties": properties,
            "context": {
                "library": {"name": "@wrapt/flags-node", "version": "1.0.0"},
                "harness": {"source": "server", "release": "2026.10.1", "environment": "production"},
            },
        });
        if let Some(user) = identity["userId"].as_str() {
            message["userId"] = json!(user);
        }
        if let Some(anon) = identity["anonymousId"].as_str() {
            message["anonymousId"] = json!(anon);
        }
        if let Some(account) = identity["accountId"].as_str() {
            message["context"]["groupId"] = json!(account);
        }
        out.push(message);
    }
    out
}

#[derive(Debug, PartialEq, clickhouse::Row, serde::Serialize, serde::Deserialize)]
struct ExposureRow {
    experiment_key: String,
    experiment_id: String,
    phase: u16,
    variation_key: String,
    variation_index: u8,
    unit_type: String,
    unit_id: String,
    person_id: String,
    flag_key: String,
    hash_version: u8,
    sdk: String,
    sdk_version: String,
    source: String,
    consent_analytics: i8,
}

#[tokio::test]
async fn the_exposure_scenarios_reach_experiment_exposures_through_the_view() {
    let Some(test) = TestClickHouse::require("conformance_exposures") else {
        return;
    };
    test.ensure_dict_user().await;
    let dbs = test.databases(&["analytics", "dim"]);
    let handle = test.handle(dbs.clone());
    let migrations: Vec<Migration> = SCHEMA
        .migrations
        .iter()
        .map(|m| Migration {
            version: m.version,
            name: m.name,
            sql: m.sql,
        })
        .collect();
    let migrations: &'static [Migration] = Box::leak(migrations.into_boxed_slice());
    let spec = SchemaSpec {
        owner: SCHEMA.owner,
        databases: SCHEMA.databases,
        ledger_database: SCHEMA.ledger_database,
        migrations,
    };
    run(&handle, &spec, handle.databases(), &test.lock())
        .await
        .unwrap();
    let db = dbs.get("analytics").unwrap().to_owned();

    let dir = vectors::vectors_dir().join("flags/scenarios");
    let mut scenarios: Vec<(String, Value)> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .map(|p| {
            (
                p.file_stem().unwrap().to_string_lossy().into_owned(),
                serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap(),
            )
        })
        .collect();
    scenarios.sort_by(|a, b| a.0.cmp(&b.0));
    assert!(scenarios.len() >= 15);

    let snap = snapshot();
    let mut total = 0;
    for (index, (name, scenario)) in scenarios.iter().enumerate() {
        let mut messages = scenario_messages(scenario);
        if messages.is_empty() {
            continue;
        }
        // Distinct message ids per scenario so every scenario's rows can be told apart.
        for (i, m) in messages.iter_mut().enumerate() {
            m["messageId"] = json!(support::fixtures::msg_id(
                u32::try_from(1_000 + index * 10 + i).unwrap()
            ));
        }
        // The message ids are UUIDs, so they are the event uuids.
        let uuids: Vec<String> = messages
            .iter()
            .map(|m| m["messageId"].as_str().unwrap().to_owned())
            .collect();
        let cookies = RequestCookies::default();
        let ctx = RequestContext {
            endpoint: Endpoint::Server,
            property: &snap.properties[0],
            snapshot: &snap,
            client_ip: Some(SERVER_IP.parse().unwrap()),
            hint_ip: None,
            user_agent: "node",
            cookies: &cookies,
            country_header: None,
            region_header: None,
            received_at: "2026-10-27T10:00:00Z".parse().unwrap(),
            sent_at: Some("2026-10-27T10:00:00Z".parse().unwrap()),
            batch_id: Uuid::from_u128(0xBA7C),
        };
        let mut outcome = pipeline(false).process(&ctx, messages);
        assert!(
            outcome.rejected.is_empty(),
            "{name}: {:?}",
            outcome.rejected
        );
        let rows = Rows::from_outcome(&mut outcome);
        // The batcher stamps the batch id; the sink inserts the sealed batch as the edge does.
        let batch_id = Uuid::now_v7();
        let mut rows = rows;
        rows.events.iter_mut().for_each(|e| e.batch_id = batch_id);
        let batch = SealedBatch {
            id: batch_id,
            sealed_at: "2026-10-27T10:00:00Z".parse().unwrap(),
            rows,
            bytes: 0,
        };
        ClickHouseSink::new(&handle, &db)
            .insert(Table::Events, &batch)
            .await
            .unwrap_or_else(|e| panic!("{name}: {e}"));

        let list = uuids
            .iter()
            .map(|u| format!("'{u}'"))
            .collect::<Vec<_>>()
            .join(", ");
        let stored: u64 = handle
            .client()
            .query_raw(&format!(
                "SELECT uniqExact(uuid) FROM {db}.events WHERE toString(uuid) IN ({list})"
            ))
            .fetch_one()
            .await
            .unwrap();
        assert_eq!(stored, uuids.len() as u64, "{name}: events stored");
        let sql = format!(
            "SELECT experiment_key, toString(experiment_id) AS experiment_id, phase, variation_key, \
             variation_index, unit_type, unit_id, toString(person_id) AS person_id, flag_key, hash_version, \
             sdk, sdk_version, source, toInt8(consent_analytics) AS consent_analytics \
             FROM {db}.experiment_exposures WHERE toString(uuid) IN ({list}) \
             ORDER BY timestamp, uuid LIMIT 1 BY uuid"
        );
        let got: Vec<ExposureRow> = handle.client().query_raw(&sql).fetch_all().await.unwrap();
        let want = scenario["expect"]["exposures"].as_array().unwrap();
        assert_eq!(got.len(), want.len(), "{name}");
        for (row, exposure) in got.iter().zip(want) {
            let text = |k: &str| exposure[k].as_str().unwrap().to_owned();
            assert_eq!(row.experiment_key, text("experiment_key"), "{name}");
            assert_eq!(row.experiment_id, text("experiment_id"), "{name}");
            assert_eq!(
                u64::from(row.phase),
                exposure["phase"].as_u64().unwrap(),
                "{name}"
            );
            assert_eq!(row.variation_key, text("variation_key"), "{name}");
            assert_eq!(
                u64::from(row.variation_index),
                exposure["variation_index"].as_u64().unwrap(),
                "{name}"
            );
            assert_eq!(row.unit_type, text("unit_type"), "{name}");
            assert_eq!(row.unit_id, text("unit_id"), "{name}");
            assert_eq!(row.flag_key, text("flag_key"), "{name}");
            assert_eq!(
                u64::from(row.hash_version),
                exposure["hash_version"].as_u64().unwrap(),
                "{name}"
            );
            assert!(!row.sdk.is_empty() && !row.sdk_version.is_empty(), "{name}");
            assert_eq!(row.source, "server", "{name}");
            // A server message without consent signals is `unknown` (0), which the view keeps.
            assert_eq!(row.consent_analytics, 0, "{name}");
            // The person id of an exposure is the ingest-time person (ADR-0062).
            let person = match scenario["identity"]["userId"].as_str() {
                Some(user) => ids::person_id_for_user(NAMESPACE, user),
                None => ids::person_id_for_anonymous(NAMESPACE, &row.unit_id),
            };
            assert_eq!(row.person_id, person.to_string(), "{name}");
        }
        total += got.len();
    }
    assert!(total >= 6, "{total}");
}
