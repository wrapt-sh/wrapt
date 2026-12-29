//! CM3a end to end with the production adapters and a real ClickHouse: sessions that carry the
//! campaign's slug and person-level conversions are read through the C3 attribution kind, the
//! measurement, the lead list and the funnel reconcile, a retraction lowers the goal's current
//! value, and a launch leaves exactly one annotation. Needs `WRAPT_TEST_CLICKHOUSE_*` (the test
//! skips without them and fails under `CI`). Fictional data only.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_analytics_ingest::rows::EventRow;
use wrapt_clickhouse::ClickHouse;

use crate::api_campaigns::client::{Api, Reply};
use crate::support::analytics_world::{World, event, ms, uuid, world_in_memory};

const NS: &str = "acme.example";

struct Seed {
    handle: ClickHouse,
    db: String,
    dim: String,
    web: u16,
    next: u128,
}

impl Seed {
    async fn exec(&self, sql: &str) {
        self.handle
            .execute(&sql.replace("{a}", &self.db).replace("{d}", &self.dim))
            .await
            .unwrap();
    }

    /// A session row and the production pageview that opened it (the sessions read counts only
    /// sessions whose key has an event in the range).
    async fn session(&mut self, key: &str, person: u128, start: &str, campaign: &str) {
        self.next += 1;
        let mut e: EventRow = event(self.next, self.web, person, start, 1);
        e.session_id = key.into();
        let client = self.handle.insert_client().with_database(&self.db);
        let mut insert = client.insert::<EventRow>("events").await.unwrap();
        insert.write(&e).await.unwrap();
        insert.end().await.unwrap();
        self.exec(&format!(
            "INSERT INTO {{a}}.sessions (property_id, namespace, session_key, key_date, person_id, \
             anonymous_id, id_mode, start, `end`, pageviews, entry_path, utm_source, utm_medium, \
             utm_campaign, channel, goals, consent_analytics, version, is_deleted) \
             SELECT {web}, '{NS}', '{key}', toDate(fromUnixTimestamp64Milli({s}, 'UTC')), '{p}', \
             'anon', 'cookie', fromUnixTimestamp64Milli({s}, 'UTC'), fromUnixTimestamp64Milli({e}, 'UTC'), \
             2, '/landing', 'src', 'med', '{campaign}', 'Paid Search', ['signup'], 'granted', 1, 0",
            web = self.web,
            p = uuid(person),
            s = ms(start),
            e = ms(start) + 60_000,
        ))
        .await;
    }

    async fn convert(&mut self, person: u128, when: &str) {
        self.next += 1;
        let mut e: EventRow = event(self.next, self.web, person, when, 1);
        e.event = "signup_completed".into();
        e.path = "/thanks".into();
        e.consent_analytics = 1;
        let client = self.handle.insert_client().with_database(&self.db);
        let mut insert = client.insert::<EventRow>("events").await.unwrap();
        insert.write(&e).await.unwrap();
        insert.end().await.unwrap();
    }

    /// Joins a visitor to a CRM person through the email HMAC, as the CRM sync does.
    async fn crm_key(&self, person: u128, hmac_char: char, key: &str) {
        let hmac = hmac_char.to_string().repeat(64);
        self.exec(&format!(
            "INSERT INTO {{a}}.persons (namespace, person_id, email_domain, email_sha256, email_hmac, \
             first_seen, first_touch_channel, first_touch_source, first_touch_campaign, version, is_deleted) \
             SELECT '{NS}', '{p}', 'leads.example', repeat('0', 64), '{hmac}', now64(3), '', '', '', 1, 0",
            p = uuid(person),
        ))
        .await;
        self.exec(&format!(
            "INSERT INTO {{d}}.person_email (email_hmac, person_id, person_key, version, is_deleted) \
             SELECT '{hmac}', '{p}', '{key}', 1, 0",
            p = uuid(person),
        ))
        .await;
    }
}

async fn crm_person(api: &Api, name: &str, email: &str) -> String {
    let p = &api.t.app.platform;
    let system = wrapt_core::Ctx::system("campaigns.measured_tests", p.clock.clone());
    let person: wrapt_crm_api::CreatePerson = serde_json::from_value(
        json!({"full_name": name, "emails": [{"email": email, "primary": true}]}),
    )
    .unwrap();
    wrapt_app::modules::crm::service(p)
        .create_person(&system, person)
        .await
        .unwrap()
        .key
}

async fn settle(api: &Api) {
    api.drain().await;
    let report = wrapt_testkit::jobs::drain_until_idle(
        &api.t.app.jobs,
        api.t.test.db(),
        wrapt_testkit::jobs::DrainOptions::new(),
    )
    .await
    .unwrap();
    assert_eq!(report.discarded, 0, "{report:?}");
    assert_eq!(report.retried, 0, "{report:?}");
}

fn touch_event(person: &str, campaign: &str) -> Value {
    serde_json::to_value(wrapt_crm_api::PersonTouchRecordedV1 {
        person: person.to_owned(),
        person_id: Uuid::now_v7(),
        first_touch: Some(wrapt_crm_api::PersonTouchV1 {
            channel: "Paid Search".to_owned(),
            source: Some("src".to_owned()),
            medium: Some("med".to_owned()),
            campaign: Some(campaign.to_owned()),
            at: Some("2026-10-27T11:00:00Z".parse().unwrap()),
        }),
        last_touch: None,
        self_reported: None,
        event_id: Uuid::now_v7(),
    })
    .unwrap()
}

async fn measurement(api: &Api, key: &str) -> Reply {
    let r = api.get(&api.tom, key, "/measurement").await;
    assert_eq!(r.status, 200, "{}", r.show());
    r
}

async fn leads(api: &Api, key: &str) -> Vec<Value> {
    let r = api
        .call(
            &api.tom,
            "GET",
            "/api/v1/campaigns/{key}/leads",
            &format!("/api/v1/campaigns/{key}/leads?include_retracted=true"),
            &[],
            None,
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.show());
    r.body["items"].as_array().unwrap().clone()
}

/// Puts `crm.person.touch_recorded` into the outbox as the CRM would; the consumers run on the
/// next drain.
async fn emit_touch(api: &Api, person: &str, campaign: &str) {
    let acl = serde_json::to_value(wrapt_events::AclSnapshot {
        project_id: None,
        also_projects: Vec::new(),
        shared_projects: Vec::new(),
        contacts: Vec::new(),
        besides_contacts: None,
        data_classes: Vec::new(),
        visibility: wrapt_events::Visibility::Org,
        principals: Vec::new(),
        data_class: None,
    })
    .unwrap();
    let p = &api.t.app.platform;
    sqlx::query(
        "INSERT INTO events.outbox (id, occurred_at, type, schema_version, module, actor, \
         subject_ref, subject_id, payload, acl, correlation_id) \
         VALUES ($1, $2, 'crm.person.touch_recorded', 1, 'crm', $3, $4, $5, $6, $7, $8)",
    )
    .bind(Uuid::now_v7())
    .bind(p.clock.now())
    .bind(
        serde_json::to_value(
            wrapt_core::Ctx::system("campaigns.measured_tests", p.clock.clone()).actor(),
        )
        .unwrap(),
    )
    .bind(person)
    .bind(Uuid::now_v7())
    .bind(touch_event(person, campaign))
    .bind(acl)
    .bind(Uuid::now_v7())
    .execute(api.t.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn a_launched_campaign_is_measured_from_sessions_and_conversions() {
    let Some(w) = world_in_memory("campaigns_measured").await else {
        return;
    };
    let World {
        t, _ch, handle, db, ..
    } = w;
    let dim = handle.databases().get("dim").unwrap().to_owned();
    let web: i16 = sqlx::query_scalar(
        "INSERT INTO analytics.property (slug, name, kind, namespace, timezone, created_at, updated_at, project_id)
         VALUES ('acme-web', 'Fictional site', 'web', $1, 'UTC', now(), now(), '01930000-0000-7000-8000-00000000de01') RETURNING id",
    )
    .bind(NS)
    .fetch_one(t.test.admin())
    .await
    .unwrap();
    let mut seed = Seed {
        handle,
        db,
        dim,
        web: u16::try_from(web).unwrap(),
        next: 0x7000,
    };
    crate::support::grant_platform_roles(&t.test).await;
    let api = Api::on(t).await;
    let tom = &api.tom;

    // The goal metric: unique signups per person.
    let status = api
        .raw(
            &api.maya,
            "POST",
            "/api/v1/analytics/catalog/metrics",
            json!({"spec": {
                "slug": "signups_per_person", "name": "Fictional signups", "source": "web",
                "namespace": NS, "type": "unique", "unit": "user", "event": "signup_completed",
            }}),
        )
        .await;
    assert_eq!(status, 201);

    // Two CRM people the visitors resolve to; a third visitor has no CRM person.
    let (jonas, mira) = (0x41_u128, 0x42_u128);
    let (nobody, other) = (0x43_u128, 0x44_u128);
    assert_eq!(
        crm_person(&api, "Jonas Example", "jonas@leads.example").await,
        "P-1"
    );
    assert_eq!(
        crm_person(&api, "Mira Example", "mira@leads.example").await,
        "P-2"
    );
    seed.crm_key(jonas, 'a', "P-1").await;
    seed.crm_key(mira, 'b', "P-2").await;

    // The campaign: launched now, a person-level goal credited by every touch (`influenced`).
    let r = api
        .create(
            tom,
            json!({"name": "Spring webinar", "type": "webinar", "slug": "spring-webinar",
                "start": "2026-10-27", "end": "2026-11-30", "channels": ["linkedin"]}),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.show());
    let key = r.body["key"].as_str().unwrap().to_owned();
    let r = api
        .send(
            tom,
            "PATCH",
            &key,
            "",
            &[("if-match", "\"1\"")],
            Some(json!({"not_trackable_reason": "Printed flyers only"})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.show());
    let goal = json!({"metric_key": "MET-1", "target": 10.0, "due_date": "2026-11-30",
        "model": "influenced", "lookback_days": 30});
    let r = api.send(tom, "POST", &key, "/goals", &[], Some(goal)).await;
    assert_eq!(r.status, 200, "{}", r.show());
    for action in ["plan", "launch"] {
        let r = api.act(tom, &key, action, json!({})).await;
        assert_eq!(r.status, 200, "{action}: {}", r.show());
    }

    // The launch leaves exactly one annotation, once the job has run (and again after a rerun).
    settle(&api).await;
    let count = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM analytics.annotation WHERE dedupe_key = 'campaign-launch:MC-1'",
        )
        .fetch_one(api.t.test.admin())
        .await
        .unwrap()
    };
    assert_eq!(count().await, 1);
    let stored: Option<Uuid> = sqlx::query_scalar("SELECT annotation_id FROM campaigns.campaign")
        .fetch_one(api.t.test.admin())
        .await
        .unwrap();
    let (annotation, kind, source, ends): (Uuid, String, Option<Uuid>, Option<String>) =
        sqlx::query_as(
            "SELECT id, kind, source_entity_id, ends_at::text FROM analytics.annotation \
             WHERE dedupe_key = 'campaign-launch:MC-1'",
        )
        .fetch_one(api.t.test.admin())
        .await
        .unwrap();
    assert_eq!(stored, Some(annotation));
    assert_eq!(kind, "campaign");
    assert!(source.is_some(), "the annotation is bound to the campaign");
    assert!(ends.is_some(), "the end date closes the annotation");

    // Visitors: three touch the campaign and convert, one touches another campaign.
    for (n, person) in [jonas, mira, nobody].into_iter().enumerate() {
        seed.session(
            &format!("m{n}"),
            person,
            "2026-10-27T11:00:00Z",
            "spring-webinar",
        )
        .await;
        seed.convert(person, "2026-10-27T12:00:00Z").await;
    }
    seed.session("o1", other, "2026-10-27T11:30:00Z", "summer-sale")
        .await;
    seed.convert(other, "2026-10-27T12:30:00Z").await;
    // The CRM recorded Jonas's touch too: the same person is on the list once, with both bases.
    emit_touch(&api, "P-1", "spring-webinar").await;
    settle(&api).await;
    api.t.clock.set("2026-10-28T10:00:00Z".parse().unwrap());

    let m = measurement(&api, &key).await;
    let goal = &m.body["goal"];
    assert_eq!(goal["state"], "measured", "{}", m.show());
    assert_eq!(goal["current"], 3.0, "{}", m.show());
    assert!(!m.body["data_through"].is_null(), "{}", m.show());
    assert_eq!(m.body["views"]["influenced"], 3, "{}", m.show());
    assert_eq!(m.body["views"]["no_crm_person"], 1, "{}", m.show());
    assert_eq!(m.body["corrections"], 0);

    // The list and the aggregate reconcile: two CRM people plus the visitor with none.
    let items = leads(&api, &key).await;
    let mut people: Vec<&str> = items
        .iter()
        .map(|l| l["person_key"].as_str().unwrap())
        .collect();
    people.sort_unstable();
    assert_eq!(people, ["P-1", "P-2"]);
    let listed = items.len() as i64 + m.body["views"]["no_crm_person"].as_i64().unwrap();
    assert_eq!(listed as f64, goal["current"].as_f64().unwrap());

    // The funnel reads the sessions of the campaign.
    let f = api.get(tom, &key, "/funnel").await;
    assert_eq!(f.status, 200, "{}", f.show());
    let reach = f.body["stages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["key"] == "reach")
        .unwrap_or_else(|| panic!("{}", f.show()));
    assert_eq!(reach["count"], 3, "{}", f.show());

    // A retraction takes the person off the list and lowers the goal's current value.
    let r = api
        .send(
            tom,
            "POST",
            &key,
            "/leads:retract",
            &[],
            Some(json!({"person_key": "P-2", "basis": "touch", "reason": "Wrong person"})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.show());
    let m = measurement(&api, &key).await;
    assert_eq!(m.body["goal"]["current"], 2.0, "{}", m.show());
    assert_eq!(m.body["corrections"], 1, "{}", m.show());
    let items = leads(&api, &key).await;
    let retracted = items.iter().find(|l| l["person_key"] == "P-2").unwrap();
    assert_eq!(retracted["retracted"], true);

    // The annotation is still one after another pass of the queue.
    settle(&api).await;
    assert_eq!(count().await, 1);
}
