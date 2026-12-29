//! Release R1 reads what release R2 wrote (ADR-0126 section 15, plan DR5a task 3). On a database
//! in the R2 shape (`fixtures/r2_shape.sql`): an adopted record (graph module `directory`, a
//! regular legacy origin, a Directory actor) reads like a record the CRM wrote, on every read
//! path; an unadopted one (legacy origin `directory`) stays out of the CRM's lists, board,
//! "Relevant" view, Inbox, suggestions, exports and counts, answers a by-key read like a record the
//! CRM does not have, and is still found by the privacy export. R1 does not adopt. Needs
//! `WRAPT_TEST_DATABASE_URL`.

use jiff::SignedDuration;
use serde_json::{Value, json};
use wrapt_core::Ctx;
use wrapt_crm_api::{CreateDeal, CreatePolicy, CrmError, ExportEntity, SubjectIdentifiers};

use crate::r2_world::{self, World, id_of};
use crate::support::{self, MAYA};

fn body<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

/// Both R2 organizations get an owner (so the "Relevant" view would list them). The adopted one
/// gets an open deal with no next action. The unadopted one gets none: a CRM facet implies
/// adoption (ADR-0126 section 15), and the CRM refuses to create a deal for it. Returns the
/// adopted deal.
async fn seed(w: &World) -> String {
    let k = &w.keys;
    for co in [&k.ad_co, &k.un_co] {
        sqlx::query("UPDATE crm.company SET owner_id = $2 WHERE id = $1")
            .bind(id_of(&w.t, co).await)
            .bind(MAYA.as_uuid())
            .execute(w.t.test.admin())
            .await
            .unwrap();
    }
    let deal: CreateDeal = body(json!({"company": k.ad_co}));
    w.crm
        .create_deal(&w.admin, deal)
        .await
        .unwrap_or_else(|e| panic!("a deal for the adopted company: {e}"))
        .key
}

/// The provider that indexes entities of `kind` since release R2: the Directory's for people and
/// companies (the CRM's facets through its port; the Directory's copy of the CRM is complete), the
/// CRM's for deals.
async fn provider_of(
    w: &World,
    kind: &str,
) -> std::sync::Arc<dyn wrapt_search_api::SearchProvider> {
    let db = w.t.app.platform.db.clone();
    if kind == "deal" {
        return wrapt_crm::search_provider(db);
    }
    sqlx::query("UPDATE directory.sync_state SET backfill_completed_at = now() WHERE id")
        .execute(w.t.test.admin())
        .await
        .unwrap();
    wrapt_directory::search_provider(
        db.clone(),
        Some(wrapt_crm::search_facets(db)),
        std::sync::Arc::new(w.t.app.platform.plugin_gate.clone()),
    )
}

/// What the entity's search provider indexes for it: its main documents.
async fn documents(w: &World, key: &str) -> Vec<wrapt_search_api::SearchDoc> {
    let kind = if key.starts_with('D') {
        "deal"
    } else {
        "person"
    };
    provider_of(w, kind)
        .await
        .documents(&w.system, id_of(&w.t, key).await)
        .await
        .unwrap()
        .map_or_else(Vec::new, |docs| docs.docs)
}

/// Whether a full listing of the provider (what a rebuild walks) names the entity.
async fn listed(w: &World, kind: &str, key: &str) -> bool {
    let id = id_of(&w.t, key).await;
    provider_of(w, kind)
        .await
        .list_ids(&w.system, kind, None, 1000)
        .await
        .unwrap()
        .contains(&id)
}

async fn get(w: &World, uri: &str) -> (u16, String) {
    let app = support::http_app(&w.t);
    let cookie = support::sign_in(&app, MAYA).await;
    let res = support::send(&app, support::get_with(uri, &cookie), None).await;
    let status = res.status().as_u16();
    (status, support::body_text(res).await)
}

fn show<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_string(v).unwrap()
}

#[tokio::test]
async fn crm_reads_directory_written_rows() {
    r2_world::run(|w| async move {
        let k = &w.keys;
        let deal = seed(&w).await;

        // By key: the adopted rows read like CRM-written ones.
        let company = w
            .crm
            .company(&w.admin, &k.ad_co)
            .await
            .unwrap_or_else(|e| panic!("get {}: {e}", k.ad_co));
        assert_eq!(company.name, "Adopted Works");
        assert_eq!(show(&company.origin), "\"web_form\"");
        let person = w
            .crm
            .person(&w.admin, &k.ad_p)
            .await
            .unwrap_or_else(|e| panic!("get {}: {e}", k.ad_p));
        assert_eq!(person.full_name.as_deref(), Some("Ada Adopted"));
        assert_eq!(person.emails[0].email, "ada@adopted.example");
        assert_eq!(person.companies[0].company.key, k.ad_co);

        // Lists and the "Relevant" view.
        for (uri, key, name) in [
            ("/api/v1/companies?view=relevant", &k.ad_co, "Adopted Works"),
            ("/api/v1/companies", &k.ad_co, "Adopted Works"),
            ("/api/v1/people", &k.ad_p, "Ada Adopted"),
        ] {
            let (status, text) = get(&w, uri).await;
            assert_eq!(status, 200, "{uri}: {text}");
            assert!(
                text.contains(key.as_str()) && text.contains(name),
                "{uri}: {text}"
            );
        }
        // Exports.
        for (entity, name) in [
            (ExportEntity::Companies, "Adopted Works"),
            (ExportEntity::Contacts, "Ada Adopted"),
            (ExportEntity::Deals, "Adopted Works"),
        ] {
            let csv = w.crm.export(&w.admin, entity).await.unwrap();
            assert!(csv.contains(name), "{csv}");
        }
        // The board and its summary.
        let board = show(&w.crm.board(&w.admin, "sales", None, None).await.unwrap());
        assert!(
            board.contains(&deal) && board.contains("Adopted Works"),
            "{board}"
        );
        // The timeline.
        w.crm
            .timeline(&w.admin, &k.ad_co, &[], None, None)
            .await
            .unwrap_or_else(|e| panic!("timeline {}: {e}", k.ad_co));
        w.crm
            .timeline_since(&w.admin, None, &[], None, Some(50))
            .await
            .unwrap();
        // Search: the adopted rows have documents and are listed for a rebuild.
        assert!(
            !documents(&w, &k.ad_co).await.is_empty(),
            "no document for {}",
            k.ad_co
        );
        assert!(
            !documents(&w, &k.ad_p).await.is_empty(),
            "no document for {}",
            k.ad_p
        );
        assert!(listed(&w, "company", &k.ad_co).await);
        assert!(listed(&w, "person", &k.ad_p).await);
        // The resolver answers for the adopted domain.
        let resolved = w
            .crm
            .resolve(&w.admin, None, Some("adopted.example"))
            .await
            .unwrap_or_else(|e| panic!("resolve: {e}"));
        assert!(show(&resolved).contains("Adopted Works"), "{resolved:?}");
    })
    .await;
}

/// Enqueues the CRM's hygiene job as the system and runs it.
async fn run_hygiene(w: &World) {
    let cx = Ctx::system("crm.tolerant.tests", w.t.clock.clone());
    let mut tx = wrapt_db::Tx::begin(&w.t.app.platform.db, wrapt_crm::SCHEMA, &cx)
        .await
        .unwrap();
    w.t.app
        .jobs
        .enqueue(
            &mut tx,
            wrapt_jobs::JobDraft::new("crm.hygiene", &json!({})),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let report = wrapt_testkit::jobs::drain_until_idle(
        &w.t.app.jobs,
        &w.t.app.platform.db,
        wrapt_testkit::jobs::DrainOptions::new(),
    )
    .await
    .unwrap();
    assert_eq!(report.discarded, 0, "{report:?}");
}

async fn raised(w: &World, deal: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM events.outbox \
         WHERE type = 'crm.deal.next_action_missing' AND subject_ref = $1",
    )
    .bind(deal)
    .fetch_one(w.t.test.admin())
    .await
    .unwrap()
}

/// Collects what a surface shows or answers wrongly, so one run names every leak.
#[derive(Default)]
struct Leaks(Vec<String>);

impl Leaks {
    fn hide(&mut self, surface: &str, text: &str) {
        if text.contains("Unadopted") || text.contains("una@unadopted") {
            let shown: String = text.chars().take(300).collect();
            self.0
                .push(format!("{surface} shows an unadopted record: {shown}"));
        }
    }

    fn check(&mut self, ok: bool, what: impl FnOnce() -> String) {
        if !ok {
            self.0.push(what());
        }
    }
}

#[tokio::test]
async fn unadopted_rows_stay_off_the_board() {
    r2_world::run(|w| async move {
        let k = &w.keys;
        let adopted_deal = seed(&w).await;
        let mut leaks = Leaks::default();

        // The board and its counts.
        match w.crm.board(&w.admin, "sales", None, None).await {
            Ok(board) => {
                let board = show(&board);
                leaks.hide("the board", &board);
                leaks.check(board.contains(&adopted_deal), || {
                    format!("the board lacks the adopted deal {adopted_deal}")
                });
            }
            Err(e) => leaks.0.push(format!("the board fails: {e}")),
        }
        match w.crm.pipeline_summary(&w.admin, "sales").await {
            Ok(summary) => leaks.check(summary.open_count == 1, || {
                format!(
                    "the summary counts {} open deals, not 1",
                    summary.open_count
                )
            }),
            Err(e) => leaks.0.push(format!("the summary fails: {e}")),
        }

        // Lists, the "Relevant" view (the unadopted company has an owner) and the deal list.
        for uri in [
            "/api/v1/companies?view=relevant",
            "/api/v1/companies?view=all",
            "/api/v1/companies",
            "/api/v1/people",
            "/api/v1/deals",
        ] {
            let (status, text) = get(&w, uri).await;
            leaks.check(status == 200, || format!("{uri} answers {status}: {text}"));
            leaks.hide(uri, &text);
            leaks.check(!text.contains(&format!("\"{}\"", k.un_co)), || {
                format!("{uri} lists {}", k.un_co)
            });
        }
        // Exports and the cross-company timeline.
        for entity in [
            ExportEntity::Companies,
            ExportEntity::Contacts,
            ExportEntity::Deals,
        ] {
            match w.crm.export(&w.admin, entity).await {
                Ok(csv) => {
                    leaks.hide("an export", &csv);
                    leaks.check(!csv.contains(&k.un_co) && !csv.contains(&k.un_p), || {
                        format!("an export names an unadopted key: {csv}")
                    });
                }
                Err(e) => leaks.0.push(format!("an export fails: {e}")),
            }
        }
        match w
            .crm
            .timeline_since(&w.admin, None, &[], None, Some(50))
            .await
        {
            Ok(page) => leaks.hide("the timeline", &show(&page)),
            Err(e) => leaks.0.push(format!("the timeline fails: {e}")),
        }

        // Inbox: hygiene reports the adopted company's unplanned deal and raises nothing for the
        // unadopted records.
        w.t.clock.advance(SignedDuration::from_hours(24 * 6));
        run_hygiene(&w).await;
        leaks.check(raised(&w, &adopted_deal).await == 1, || {
            format!("hygiene did not report the adopted deal {adopted_deal}")
        });
        let stray: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM events.outbox WHERE type LIKE 'crm.%' \
             AND (subject_ref IN ($1, $2) OR payload::text LIKE '%Unadopted%')",
        )
        .bind(&k.un_co)
        .bind(&k.un_p)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
        leaks.check(stray == 0, || {
            format!("{stray} CRM events name the unadopted records")
        });
        match w.crm.suggestions(&w.admin).await {
            Ok(list) => leaks.hide("the suggestions", &show(&list)),
            Err(e) => leaks.0.push(format!("the suggestions fail: {e}")),
        }

        // A by-key read answers like a record the CRM does not have, by key and over HTTP.
        let company = w.crm.company(&w.admin, &k.un_co).await;
        leaks.check(matches!(company, Err(CrmError::NotFound)), || {
            format!("company {} by key: {:?}", k.un_co, company.map(|c| c.name))
        });
        let status = get(&w, &format!("/api/v1/companies/{}", k.un_co)).await.0;
        leaks.check(status == 404, || {
            format!("GET company {} answers {status}", k.un_co)
        });
        let person = w.crm.person(&w.admin, &k.un_p).await;
        leaks.check(matches!(person, Err(CrmError::NotFound)), || {
            format!(
                "person {} by key: {:?}",
                k.un_p,
                person.map(|p| p.full_name)
            )
        });
        let status = get(&w, &format!("/api/v1/people/{}", k.un_p)).await.0;
        leaks.check(status == 404, || {
            format!("GET person {} answers {status}", k.un_p)
        });

        // Search: the unadopted rows are found through the plugins that made them, with nothing
        // the CRM adds, and nothing opens them for a reader of the CRM.
        for (kind, key) in [("company", &k.un_co), ("person", &k.un_p)] {
            let docs = documents(&w, key).await;
            leaks.check(!docs.is_empty() && listed(&w, kind, key).await, || {
                format!("search does not know {key}")
            });
            for doc in &docs {
                let of_crm = doc.openers.iter().flatten().any(|o| o.module == "crm");
                leaks.check(doc.plain && doc.openers.is_some() && !of_crm, || {
                    format!("the CRM opens a search document of {key}: {doc:?}")
                });
            }
        }
        leaks.check(!documents(&w, &k.ad_co).await.is_empty(), || {
            format!("the search provider lacks the adopted {}", k.ad_co)
        });

        // The privacy export still finds the unadopted person: the installation holds it.
        let privacy = wrapt_app::modules::crm::privacy(&w.t.app.platform);
        let subject = SubjectIdentifiers {
            emails: vec!["una@unadopted.example".to_owned()],
            person_refs: Vec::new(),
        };
        match privacy.find(&w.system, &subject).await {
            Ok(found) => leaks.check(!found.is_empty(), || {
                "privacy does not find the unadopted person".to_owned()
            }),
            Err(e) => leaks.0.push(format!("privacy find fails: {e}")),
        }
        match privacy.export(&w.system, &subject).await {
            Ok(bundle) => leaks.check(show(&bundle).contains("una@unadopted.example"), || {
                format!("the privacy export lacks the unadopted person: {bundle:?}")
            }),
            Err(e) => leaks.0.push(format!("privacy export fails: {e}")),
        }

        assert!(
            leaks.0.is_empty(),
            "{} expectations about the unadopted records fail:\n{}",
            leaks.0.len(),
            leaks.0.join("\n")
        );
    })
    .await;
}

/// The legacy origin stored for a CRM row.
async fn origin_of(w: &World, table: &str, key: &str) -> String {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT origin FROM crm.{table} WHERE id = $1"
    )))
    .bind(id_of(&w.t, key).await)
    .fetch_one(w.t.test.admin())
    .await
    .unwrap()
}

async fn rows_with_email(w: &World, email: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM crm.person_email WHERE email = $1")
        .bind(email)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap()
}

/// R1 keeps today's behaviour: an intake that finds a record R2 left unadopted adopts it (a
/// regular origin, in the same transaction), so the record shows and no twin is created.
#[tokio::test]
async fn r1_intake_adopts_unadopted_match() {
    r2_world::run(|w| async move {
        let k = &w.keys;
        let email = "una@unadopted.example";
        assert!(w.crm.person(&w.admin, &k.un_p).await.is_err());
        let ensured = w
            .crm
            .ensure_person(
                &w.admin,
                body(json!({"full_name": "Una Unadopted", "email": email})),
            )
            .await
            .unwrap();
        assert!(!ensured.created, "the unadopted match was not reused");
        assert_eq!(ensured.person.key, k.un_p);
        assert_ne!(origin_of(&w, "person", &k.un_p).await, "directory");
        assert_eq!(rows_with_email(&w, email).await, 1, "a twin was created");
        // Now an ordinary record: by key and in the list.
        w.crm.person(&w.admin, &k.un_p).await.unwrap();
        let (status, text) = get(&w, "/api/v1/people").await;
        assert_eq!(status, 200, "{text}");
        assert!(text.contains(k.un_p.as_str()), "{text}");
        // Another record stays unadopted.
        assert_eq!(origin_of(&w, "company", &k.un_co).await, "directory");
    })
    .await;
}

/// A meeting participant whose address belongs to an unadopted person adopts the person and the
/// company of the address's domain.
#[tokio::test]
async fn r1_meeting_participant_adopts_unadopted_match() {
    r2_world::run(|w| async move {
        let k = &w.keys;
        let email = "una@unadopted.example";
        let request: wrapt_crm_api::MatchRequest = body(json!({
            "meeting_ref": "M-9001", "owner_id": MAYA,
            "participants": [{"email": email, "display_name": "Una Unadopted"}],
        }));
        let matches = w.crm.match_participants(&w.admin, request).await.unwrap();
        assert_eq!(matches.persons.len(), 1, "{matches:?}");
        assert_eq!(matches.persons[0].key, k.un_p);
        assert_ne!(origin_of(&w, "person", &k.un_p).await, "directory");
        assert_ne!(origin_of(&w, "company", &k.un_co).await, "directory");
        assert_eq!(rows_with_email(&w, email).await, 1, "a twin was created");
        w.crm.person(&w.admin, &k.un_p).await.unwrap();
        w.crm.company(&w.admin, &k.un_co).await.unwrap();
    })
    .await;
}

/// Everything a read-only call must leave alone for the unadopted records: the CRM rows (origin,
/// version, `updated_*`), the Directory rows and every identifier assertion.
async fn untouched_state(w: &World) -> Vec<String> {
    let k = &w.keys;
    let mut out = Vec::new();
    for (sql, key) in [
        (
            "SELECT to_jsonb(x)::text FROM crm.person x WHERE id = $1",
            &k.un_p,
        ),
        (
            "SELECT to_jsonb(x)::text FROM crm.company x WHERE id = $1",
            &k.un_co,
        ),
        (
            "SELECT to_jsonb(x)::text FROM directory.person x WHERE id = $1",
            &k.un_p,
        ),
        (
            "SELECT to_jsonb(x)::text FROM directory.organization x WHERE id = $1",
            &k.un_co,
        ),
    ] {
        out.push(r2_world::scalar::<String>(&w.t, sql, id_of(&w.t, key).await).await);
    }
    let assertions: String = sqlx::query_scalar(
        "SELECT coalesce(jsonb_agg(to_jsonb(a) ORDER BY a.id)::text, '[]') \
         FROM directory.identifier_assertion a",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    out.push(assertions);
    out
}

/// A read-only resolution never adopts: `CreatePolicy::Never` by the unadopted person's address
/// and by the unadopted company's domain leaves every row as R2 wrote it.
#[tokio::test]
async fn r1_read_only_resolution_does_not_adopt() {
    r2_world::run(|w| async move {
        let before = untouched_state(&w).await;
        for email in ["una@unadopted.example", "someone-else@unadopted.example"] {
            let _ = w
                .crm
                .resolve_person(&w.admin, email, Some("Una Unadopted"), CreatePolicy::Never)
                .await;
        }
        let _ = w
            .crm
            .resolve(&w.admin, None, Some("unadopted.example"))
            .await;
        let after = untouched_state(&w).await;
        assert_eq!(before, after, "a read-only resolution changed the records");
        assert_eq!(origin_of(&w, "person", &w.keys.un_p).await, "directory");
        assert_eq!(origin_of(&w, "company", &w.keys.un_co).await, "directory");
    })
    .await;
}

/// The refs a member's search for `q` returns.
async fn search_refs(w: &World, q: &str) -> Vec<String> {
    let (status, text) = get(w, &format!("/api/v1/search?q={q}")).await;
    assert_eq!(status, 200, "{text}");
    let v: Value = serde_json::from_str(&text).unwrap();
    v["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|g| g["items"].as_array().unwrap())
        .map(|h| h["ref"].as_str().unwrap().to_owned())
        .collect()
}

async fn settle(w: &World) {
    for _ in 0..3 {
        wrapt_testkit::events::drain(&w.t.app.platform.events, w.t.test.db())
            .await
            .unwrap();
        wrapt_testkit::jobs::drain_until_idle(
            &w.t.app.jobs,
            &w.t.app.platform.db,
            wrapt_testkit::jobs::DrainOptions::new(),
        )
        .await
        .unwrap();
    }
}

/// An adoption makes the record visible in the CRM, so it reaches search: the change event the
/// CRM emits for any update drives the indexer.
#[tokio::test]
async fn r1_adoption_reaches_search() {
    r2_world::run(|w| async move {
        let k = &w.keys;
        settle(&w).await;
        let before = search_refs(&w, "Unadopted").await;
        assert!(
            !before.contains(&k.un_p) && !before.contains(&k.un_co),
            "{before:?}"
        );
        w.crm
            .ensure_person(
                &w.admin,
                body(json!({"full_name": "Una Unadopted", "email": "una@unadopted.example"})),
            )
            .await
            .unwrap();
        let request: wrapt_crm_api::MatchRequest = body(json!({
            "meeting_ref": "M-9002", "owner_id": MAYA,
            "participants": [{"email": "una@unadopted.example", "display_name": "Una Unadopted"}],
        }));
        w.crm.match_participants(&w.admin, request).await.unwrap();
        settle(&w).await;
        let after = search_refs(&w, "Unadopted").await;
        assert!(
            after.contains(&k.un_p),
            "the adopted person is not found: {after:?}"
        );
        assert!(
            after.contains(&k.un_co),
            "the adopted company is not found: {after:?}"
        );
    })
    .await;
}
