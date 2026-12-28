//! Replay of everything that creates a person, with every plugin enabled (plan DR5b task 3:
//! "replay with every plugin on (identical records, keys and CRM board)"). Web form and sign-up
//! hand-offs, Campaigns partner creation and meeting matching run in one fixed order against an
//! app with every plugin on; the CRM's people, emails, companies, domains, affiliations, match
//! decisions, graph keys and the board of the default pipeline are recorded, normalised (no
//! timestamps, no random ids), and compared with `creation_replay.expected.json`, which was
//! recorded on release R1 (before the Directory took over creation) and must
//! pass unchanged on release R2. Only the board's pricing was recorded again since: a fresh pipeline
//! assumes no pricing model. Set `WRAPT_RECORD_REPLAY` to a path to write the file instead.
//! Needs `WRAPT_TEST_DATABASE_URL`. Fictional data only.

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_crm_api::{IntakeVia, MatchFlags, MatchRequest, Participant, VisitorIdentified};

use crate::support::MAYA;
use crate::support::integrations::Api;

/// Hands one visitor over as the Web hand-off does.
async fn hand(api: &Api, n: u128, email: &str, name: &str, via: IntakeVia) {
    let p = &api.t.app.platform;
    let cx = Ctx::system("creation-replay", p.clock.clone());
    let visitor = VisitorIdentified {
        event_id: Uuid::from_u128(n),
        namespace: "acme".to_owned(),
        email: email.to_owned(),
        name: Some(name.to_owned()),
        via,
        company_hint: None,
        first_touch: None,
        last_touch: None,
        self_reported: None,
    };
    // Release R1 called the CRM's intake directly (`web_intake.get().visitor_identified`); the
    // hand-off since R2 is `hand_visitor_over`, which does the same and then asserts Web's source.
    let deps = wrapt_app::modules::web::deps(p);
    wrapt_web::hand_visitor_over(&deps, &cx, visitor, None)
        .await
        .unwrap();
}

fn participants(addresses: &[&str]) -> Vec<Participant> {
    addresses
        .iter()
        .map(|email| Participant {
            email: (*email).to_owned(),
            display_name: None,
        })
        .collect()
}

async fn rest(api: &Api, verb: &str, uri: &str, body: Option<Value>, want: u16) -> Value {
    let (status, _, body) = api.call(Some(&api.maya), verb, uri, body.as_ref()).await;
    assert_eq!(status, want, "{verb} {uri}: {body}");
    body
}

/// As [`rest`], as Tom, who works in Campaigns.
async fn rest_tom(api: &Api, verb: &str, uri: &str, body: Option<Value>, want: u16) -> Value {
    let (status, _, body) = api.call(Some(&api.tom), verb, uri, body.as_ref()).await;
    assert_eq!(status, want, "{verb} {uri}: {body}");
    body
}

/// Gives `user` the data class `crm.pii`, as an admin does (a partner's new person has an
/// address).
async fn grant_pii(api: &Api, user: wrapt_core::id::UserId) {
    use wrapt_core::principal::{DataClass, Role};
    use wrapt_identity::GrantTarget;
    let cx = crate::support::session_cx(&api.t, MAYA, Role::Admin, 0);
    api.t
        .app
        .platform
        .identity
        .grant_data_class(
            &cx,
            GrantTarget::User(user),
            DataClass::CrmPii,
            "test grant",
            None,
        )
        .await
        .unwrap();
}

/// Drops what changes from run to run: ids and timestamps.
fn normalise(v: &mut Value) {
    match v {
        Value::Object(map) => {
            map.retain(|k, _| {
                !(k == "id"
                    || k == "version"
                    || k == "etag"
                    || k.ends_with("_at")
                    || k.ends_with("_id")
                    || k == "created_by"
                    || k == "updated_by")
            });
            map.values_mut().for_each(normalise);
        }
        Value::Array(items) => items.iter_mut().for_each(normalise),
        Value::String(s) if Uuid::parse_str(s).is_ok() => *s = "<uuid>".to_owned(),
        _ => {}
    }
}

async fn rows(api: &Api, sql: &str, columns: usize) -> Vec<Value> {
    sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_all(api.t.test.admin())
        .await
        .unwrap()
        .iter()
        .map(|r| {
            Value::Array(
                (0..columns)
                    .map(|i| {
                        r.try_get::<Option<String>, _>(i)
                            .map(|s| json!(s))
                            .or_else(|_| r.try_get::<bool, _>(i).map(|b| json!(b)))
                            .or_else(|_| r.try_get::<i64, _>(i).map(|n| json!(n)))
                            .unwrap()
                    })
                    .collect(),
            )
        })
        .collect()
}

#[tokio::test]
async fn creation_replays_identically_with_every_plugin_on() {
    let api = Api::new_relaxed(&[]).await;
    let p = &api.t.app.platform;
    // `C-1` Kestrel Robotics with an open deal; `C-2` Northwind Logistics without one.
    rest(
        &api,
        "POST",
        "/api/v1/companies",
        Some(json!({"name": "Kestrel Robotics", "domains": ["kestrel.example"], "deal": {}})),
        201,
    )
    .await;
    rest(
        &api,
        "POST",
        "/api/v1/companies",
        Some(json!({"name": "Northwind Logistics", "domains": ["northwind.example"]})),
        201,
    )
    .await;

    // Web forms: an unknown domain, a known company, a workspace domain, a disposable one.
    hand(
        &api,
        1,
        "lena@form-new.example",
        "Lena Form",
        IntakeVia::Form,
    )
    .await;
    hand(
        &api,
        2,
        "finn@kestrel.example",
        "Finn Form",
        IntakeVia::Form,
    )
    .await;
    hand(
        &api,
        3,
        "ivo@wrapt.example",
        "Ivo Internal",
        IntakeVia::Form,
    )
    .await;
    hand(
        &api,
        4,
        "dex@mailinator.com",
        "Dex Disposable",
        IntakeVia::Form,
    )
    .await;
    // Web sign-ups: a company with an open deal creates, one without and an unknown one do not.
    hand(
        &api,
        5,
        "sven@kestrel.example",
        "Sven Signup",
        IntakeVia::Signup,
    )
    .await;
    hand(
        &api,
        6,
        "nia@northwind.example",
        "Nia Signup",
        IntakeVia::Signup,
    )
    .await;
    hand(
        &api,
        7,
        "ula@signup-unknown.example",
        "Ula Signup",
        IntakeVia::Signup,
    )
    .await;
    // The same form twice: found, not created again.
    hand(
        &api,
        8,
        "lena@form-new.example",
        "Lena Form",
        IntakeVia::Form,
    )
    .await;

    // Campaigns: a partner with a new person, one with the same address in another campaign
    // (found, not created again), one at a known company.
    grant_pii(&api, crate::support::TOM).await;
    let mut keys = Vec::new();
    for slug in ["replay", "replay-again"] {
        let campaign = rest_tom(
            &api,
            "POST",
            "/api/v1/campaigns",
            Some(
                json!({"name": format!("Campaign {slug}"), "type": "webinar", "slug": slug,
                "start": "2026-11-10", "end": "2026-12-10", "channels": ["linkedin"]}),
            ),
            201,
        )
        .await;
        keys.push(campaign["key"].as_str().unwrap().to_owned());
    }
    for (campaign, outlet, person) in [
        (
            0,
            "Blog One",
            json!({"full_name": "Pat Partner", "email": "pat@blog.example"}),
        ),
        (
            1,
            "Blog Two",
            json!({"full_name": "Pat Again", "email": "pat@blog.example"}),
        ),
        (
            0,
            "Blog Three",
            json!({"full_name": "Quinn Partner", "email": "quinn@kestrel.example"}),
        ),
    ] {
        rest_tom(
            &api,
            "POST",
            &format!("/api/v1/campaigns/{}/partners", keys[campaign]),
            Some(json!({"new_person": person, "outlet": outlet})),
            201,
        )
        .await;
    }

    // Meetings: new people at a known company, a private and a recruiting meeting, a free-mail
    // address, the workspace domain.
    let cx = Ctx::system("creation-replay", p.clock.clone());
    let crm = wrapt_app::modules::crm::service(p);
    let request = |meeting: &str, who: &[&str], private: bool, recruiting: bool| MatchRequest {
        meeting_ref: meeting.to_owned(),
        owner_id: MAYA,
        participants: participants(who),
        flags: MatchFlags {
            private,
            recruiting,
        },
    };
    for req in [
        request(
            "M-1",
            &[
                "mia@kestrel.example",
                "pete@northwind.example",
                "lena@form-new.example",
            ],
            false,
            false,
        ),
        request("M-2", &["priv@kestrel.example"], true, false),
        request("M-3", &["rec@kestrel.example"], false, true),
        request(
            "M-4",
            &["gil@gmail.com", "oli@wrapt.example", "dex@mailinator.com"],
            false,
            false,
        ),
    ] {
        crm.match_participants(&cx, req).await.unwrap();
    }

    let pipelines = rest(&api, "GET", "/api/v1/crm/pipelines", None, 200).await;
    let slug = pipelines
        .as_array()
        .cloned()
        .or_else(|| pipelines["items"].as_array().cloned())
        .and_then(|a| a.first().map(|p| p["slug"].as_str().unwrap().to_owned()))
        .expect("a pipeline");
    let mut board = rest(
        &api,
        "GET",
        &format!("/api/v1/crm/pipelines/{slug}/board"),
        None,
        200,
    )
    .await;
    normalise(&mut board);

    let record = json!({
        "people": rows(&api,
            "SELECT 'P-' || number, full_name, status, origin FROM crm.person ORDER BY number", 4).await,
        "emails": rows(&api,
            "SELECT 'P-' || p.number, e.email, e.is_primary FROM crm.person_email e \
             JOIN crm.person p ON p.id = e.person_id ORDER BY p.number, e.email", 3).await,
        "companies": rows(&api,
            "SELECT 'C-' || number, name, status, origin FROM crm.company ORDER BY number", 4).await,
        "domains": rows(&api,
            "SELECT 'C-' || c.number, d.domain FROM crm.company_domain d \
             JOIN crm.company c ON c.id = d.company_id ORDER BY c.number, d.domain", 2).await,
        "affiliations": rows(&api,
            "SELECT 'P-' || p.number, 'C-' || c.number, a.is_current FROM crm.affiliation a \
             JOIN crm.person p ON p.id = a.person_id JOIN crm.company c ON c.id = a.company_id \
             ORDER BY p.number, c.number", 3).await,
        "decisions": rows(&api,
            "SELECT subject_kind, subject_key, caller, coalesce(caller_ref, ''), \
             coalesce(result_ref, ''), rule FROM crm.match_decision \
             ORDER BY subject_kind, subject_key, caller, caller_ref, result_ref, rule", 6).await,
        "keys": rows(&api,
            "SELECT prefix || '-' || number, state, title FROM graph.entity \
             WHERE prefix IN ('P', 'C', 'D') ORDER BY prefix, number", 3).await,
        "board": board,
    });

    if let Ok(path) = std::env::var("WRAPT_RECORD_REPLAY") {
        std::fs::write(path, serde_json::to_string_pretty(&record).unwrap() + "\n").unwrap();
        return;
    }
    let expected: Value = serde_json::from_str(include_str!("creation_replay.expected.json"))
        .expect("the recorded expectation");
    for section in expected.as_object().unwrap().keys() {
        assert_eq!(
            record[section], expected[section],
            "the {section} differ from release R1's"
        );
    }
    assert_eq!(record, expected);
}
