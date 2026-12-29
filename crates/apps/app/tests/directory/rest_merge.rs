//! Merging and undoing over REST (ADR-0126 sections 8, 9 and 13, plan DR5c part 2):
//! `POST /api/v1/directory/{ref}:merge` and `{ref}:unmerge`. Administrators only, never agents;
//! the merge and its undo are the Directory's `DirectoryMerges`, so what a plugin restores, what is
//! kept and what refuses an undo are tested there. These tests prove the REST surface: who may
//! call it, the answers, the validation, a plugin purged since the merge, and that REST widens
//! nothing the CRM's own merge route does not already allow (the DR5a grant shapes). Needs
//! `WRAPT_TEST_DATABASE_URL`.

use std::collections::BTreeSet;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_authz::effective_classes;
use wrapt_core::Ctx;
use wrapt_core::principal::{DataClass, DataClassSet, Role};
use wrapt_identity::CreatePat;
use wrapt_plugins_api::{PluginState, PluginsService};

use crate::authz_equivalence::{Cred, KEYS, World};
use crate::entity_sources::copy;
use crate::merge::{force_state, world_with_files};
use crate::merge_plugins::run_jobs;
use crate::peek::{Peek, peek_for, peek_world};
use crate::r2_world::id_of;
use crate::support::{self, MAYA, TOM, body_json, send};
use crate::unmerge_meetings::{key_of, meeting, participant};

impl Peek {
    /// An administrator who may merge: the CRM's write and admin scopes (its own merge route takes
    /// `crm:admin`) next to `harness:admin`.
    async fn writer(&self) -> String {
        self.token(
            MAYA,
            Role::Admin,
            &[
                "crm:read",
                "crm:write",
                "crm:admin",
                "harness:admin",
                "dc:crm.pii",
                "dc:analytics.pii",
                "dc:revenue",
            ],
        )
        .await
    }

    async fn post(&self, token: &str, path: &str, body: Value) -> (u16, Value) {
        let request = Request::builder()
            .method("POST")
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap();
        let response = send(&self.app, request, None).await;
        (response.status().as_u16(), body_json(response).await)
    }

    /// `:merge` of `from` into `survivor`.
    async fn merge(&self, token: &str, survivor: &str, from: &str) -> (u16, Value) {
        self.post(
            token,
            &format!("/api/v1/directory/{survivor}:merge"),
            json!({ "from": from }),
        )
        .await
    }

    /// `:unmerge` of `record`, addressed by `reference`.
    async fn unmerge(&self, token: &str, reference: &str, record: Uuid) -> (u16, Value) {
        self.post(
            token,
            &format!("/api/v1/directory/{reference}:unmerge"),
            json!({ "merge_id": record }),
        )
        .await
    }

    /// Merges over REST as the administrator and returns the merge record.
    async fn merged(&self, admin: &str, survivor: &str, from: &str) -> Uuid {
        let (status, body) = self.merge(admin, survivor, from).await;
        assert_eq!(status, 200, "{body}");
        body["merge_id"].as_str().unwrap().parse().unwrap()
    }

    async fn status_of(&self, token: &str, reference: &str) -> String {
        self.ok(token, reference).await["status"]
            .as_str()
            .unwrap()
            .to_owned()
    }
}

impl Peek {
    /// Whole days from the merge `record`'s time to `undo_until` (the answer's timestamp text),
    /// measured on the record's own clock.
    async fn days_after_merge(&self, record: Uuid, undo_until: &str) -> i64 {
        sqlx::query_scalar(
            "SELECT (extract(epoch FROM ($2::text::timestamptz - at)) / 86400)::bigint \
             FROM directory.merge_record WHERE id = $1",
        )
        .bind(record)
        .bind(undo_until)
        .fetch_one(self.w.t.test.admin())
        .await
        .unwrap()
    }
}

/// An administrator merges two people and undoes it; a member is refused both. The same for two
/// organizations.
#[tokio::test]
async fn rest_merge_and_unmerge_admin_only() {
    let p = peek_world().await;
    let (loser_key, _) = p.w.person("Lena Loser", "lena@restmerge.example").await;
    let (survivor_key, _) = p.w.person("Sam Survivor", "sam@restmerge.example").await;
    let admin = p.writer().await;
    let member = p
        .token(
            TOM,
            Role::Member,
            &["crm:read", "crm:write", "dc:crm.pii", "dc:analytics.pii"],
        )
        .await;

    // A member, even with the CRM's write scope, is refused and nothing changes.
    let (status, body) = p.merge(&member, &survivor_key, &loser_key).await;
    assert_eq!(status, 403, "{body}");
    assert_eq!(p.status_of(&admin, &loser_key).await, "active");

    let (status, done) = p.merge(&admin, &survivor_key, &loser_key).await;
    assert_eq!(status, 200, "{done}");
    assert_eq!(done["from_ref"], json!(loser_key));
    assert_eq!(done["into_ref"], json!(survivor_key));
    let record: Uuid = done["merge_id"].as_str().unwrap().parse().unwrap();
    let days = p
        .days_after_merge(record, done["undo_until"].as_str().unwrap())
        .await;
    assert_eq!(days, 90, "undo_until is 90 days after the merge: {done}");
    assert_eq!(p.status_of(&admin, &loser_key).await, "merged");
    let peek = p.ok(&admin, &survivor_key).await;
    assert_eq!(peek["merges"][0]["merge_id"], json!(record), "{peek}");

    // The member cannot undo it either.
    let (status, body) = p.unmerge(&member, &survivor_key, record).await;
    assert_eq!(status, 403, "{body}");
    assert_eq!(p.status_of(&admin, &loser_key).await, "merged");

    let (status, undone) = p.unmerge(&admin, &survivor_key, record).await;
    assert_eq!(status, 200, "{undone}");
    assert_eq!(undone["merge_id"], json!(record));
    assert_eq!(undone["from_ref"], json!(loser_key));
    assert_eq!(undone["into_ref"], json!(survivor_key));
    assert!(undone["kept"].is_array(), "{undone}");
    assert!(undone["restored"]["identifiers"].is_i64(), "{undone}");
    assert_eq!(p.status_of(&admin, &loser_key).await, "active");
    assert_eq!(p.ok(&admin, &survivor_key).await["merges"], json!([]));

    // Organizations the same way (the loser's own key also addresses its merge record).
    let (loser_org, _) = p.w.company("Alpha Works", "alpha-works.example").await;
    let (survivor_org, _) = p.w.company("Beta Works", "beta-works.example").await;
    let (status, body) = p.merge(&member, &survivor_org, &loser_org).await;
    assert_eq!(status, 403, "{body}");
    let record = p.merged(&admin, &survivor_org, &loser_org).await;
    assert_eq!(p.status_of(&admin, &loser_org).await, "merged");
    let (status, body) = p.unmerge(&member, &loser_org, record).await;
    assert_eq!(status, 403, "{body}");
    let (status, undone) = p.unmerge(&admin, &loser_org, record).await;
    assert_eq!(status, 200, "{undone}");
    assert_eq!(undone["into_ref"], json!(survivor_org));
    assert_eq!(p.status_of(&admin, &loser_org).await, "active");
}

/// The four reasons an undo is refused are 409 with the reason; nothing changes.
#[tokio::test]
async fn rest_unmerge_409_reasons() {
    let p = peek_world().await;
    let admin = p.writer().await;
    let conflict = |body: &Value| body["reason"].as_str().unwrap_or_default().to_owned();

    // Already undone.
    let (a, _) = p.w.person("Ann One", "ann@reasons.example").await;
    let (b, _) = p.w.person("Bob Two", "bob@reasons.example").await;
    let (c, _) = p.w.person("Cy Three", "cy@reasons.example").await;
    let first = p.merged(&admin, &b, &a).await;
    let (status, body) = p.unmerge(&admin, &b, first).await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = p.unmerge(&admin, &b, first).await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(conflict(&body), "already_undone", "{body}");

    // The survivor was merged again later: undo the later merge first.
    let first = p.merged(&admin, &b, &a).await;
    let second = p.merged(&admin, &c, &b).await;
    let (status, body) = p.unmerge(&admin, &b, first).await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(conflict(&body), "unmerge_conflict", "{body}");
    assert_eq!(p.status_of(&admin, &a).await, "merged");
    let (status, body) = p.unmerge(&admin, &c, second).await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = p.unmerge(&admin, &b, first).await;
    assert_eq!(status, 200, "{body}");

    // Past the 90 days.
    let (d, _) = p.w.person("Di Four", "di@reasons.example").await;
    let (e, _) = p.w.person("Ed Five", "ed@reasons.example").await;
    let closed = p.merged(&admin, &e, &d).await;
    sqlx::query(
        "UPDATE directory.merge_record SET undo_until = now() - interval '1 minute' WHERE id = $1",
    )
    .bind(closed)
    .execute(p.w.t.test.admin())
    .await
    .unwrap();
    let (status, body) = p.unmerge(&admin, &e, closed).await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(conflict(&body), "unmerge_window_closed", "{body}");
    assert_eq!(p.status_of(&admin, &d).await, "merged");

    // A record written before undo existed (no `format: 2`).
    let (f, _) = p.w.person("Flo Six", "flo@reasons.example").await;
    let (g, _) = p.w.person("Gus Seven", "gus@reasons.example").await;
    let old = p.merged(&admin, &g, &f).await;
    sqlx::query(
        "UPDATE directory.merge_record SET moved = '{\"identifiers\": 1, \"relations\": 0}' \
         WHERE id = $1",
    )
    .bind(old)
    .execute(p.w.t.test.admin())
    .await
    .unwrap();
    let (status, body) = p.unmerge(&admin, &g, old).await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(conflict(&body), "unmerge_unavailable", "{body}");
    assert_eq!(p.status_of(&admin, &f).await, "merged");
}

/// A merge of a record with itself or with another kind is 422; an unknown record is 404, also an
/// undo addressed by a record that is not part of the merge.
#[tokio::test]
async fn rest_merge_validation() {
    let p = peek_world().await;
    let admin = p.writer().await;
    let (person, _) = p.w.person("Pat Person", "pat@validation.example").await;
    let (other, _) = p.w.person("Olga Other", "olga@validation.example").await;
    let (company, _) = p.w.company("Acme Works", "acme-works.example").await;

    let (status, body) = p.merge(&admin, &person, &person).await;
    assert_eq!(status, 422, "same record: {body}");
    let (status, body) = p.merge(&admin, &person, &company).await;
    assert_eq!(status, 422, "a company into a person: {body}");
    let (status, body) = p.merge(&admin, &company, &person).await;
    assert_eq!(status, 422, "a person into a company: {body}");
    let (status, body) = p.merge(&admin, &person, "not-a-key").await;
    assert_eq!(status, 422, "a malformed key: {body}");
    let (status, body) = p.merge(&admin, &person, "P-99999").await;
    assert_eq!(status, 404, "unknown from: {body}");
    let (status, body) = p.merge(&admin, "P-99999", &person).await;
    assert_eq!(status, 404, "unknown survivor: {body}");
    assert_eq!(p.status_of(&admin, &person).await, "active");

    // An undo needs the merge record, and the address must be one of its two records.
    let record = p.merged(&admin, &person, &other).await;
    let (status, body) = p.unmerge(&admin, &company, record).await;
    assert_eq!(status, 404, "not part of the merge: {body}");
    let (status, body) = p.unmerge(&admin, &person, Uuid::now_v7()).await;
    assert_eq!(status, 404, "unknown record: {body}");
    assert_eq!(p.status_of(&admin, &other).await, "merged");
    // The merged-away record's own key is a valid address.
    let (status, body) = p.unmerge(&admin, &other, record).await;
    assert_eq!(status, 200, "{body}");
}

/// A person merge after which Meetings re-pointed a participant, then Meetings is purged: the
/// peek says Meetings has nothing to restore, the undo succeeds, Meetings' undo path does nothing
/// and records no error for the purged plugin, and nothing comes back into its schema (ADR-0126
/// section 8).
#[tokio::test]
async fn unmerge_after_plugin_purged() {
    let p = peek_for(world_with_files().await).await;
    let w = &p.w;
    let (survivor_key, survivor) = w.person("Sam Survivor", "sam@purged.example").await;
    let loser = w.web_person("web-analytics", "wes@purged.example").await;
    let loser_key = key_of(w, loser).await;
    let meeting = meeting(w, 9801).await;
    participant(w, meeting, &loser_key).await;

    // The loser is known to Web alone, so the administrator needs Web too.
    let scopes = [
        "crm:read",
        "crm:write",
        "crm:admin",
        "web:admin",
        "harness:admin",
        PII,
    ];
    let admin = p.token(MAYA, Role::Admin, &scopes).await;
    let record = p.merged(&admin, &survivor_key, &loser_key).await;
    w.drain().await;
    run_jobs(w).await;
    let logged = w
        .count(&format!(
            "SELECT count(*) FROM meetings.merge_move WHERE merge_record_id = '{record}'"
        ))
        .await;
    assert!(logged > 0, "Meetings logged what it moved");
    let _ = survivor;

    force_state(
        &w.t,
        "meetings",
        wrapt_plugins_api::PluginState::Maintenance,
    )
    .await;
    w.t.app
        .platform
        .plugins
        .purge(&w.admin, "meetings", "meetings")
        .await
        .unwrap();

    let peek = p.ok(&admin, &survivor_key).await;
    let missing: Vec<&str> = peek["merges"][0]["nothing_to_restore"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["plugin"].as_str().unwrap())
        .collect();
    assert!(missing.contains(&"meetings"), "{peek}");
    let before = w.count("SELECT count(*) FROM meetings.participant").await;
    assert_eq!(before, 0, "the purge emptied Meetings");

    let (status, body) = p.unmerge(&admin, &survivor_key, record).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(p.status_of(&admin, &loser_key).await, "active");
    assert_eq!(p.ok(&admin, &survivor_key).await["merges"], json!([]));

    // Meetings' consumer and reconciler: nothing fails, nothing is parked, nothing is recreated.
    let events = w.drain().await;
    assert!(events.parked.values().all(|n| *n == 0), "{events:?}");
    let jobs = wrapt_testkit::jobs::drain_until_idle(
        &w.t.app.jobs,
        &w.t.app.platform.db,
        wrapt_testkit::jobs::DrainOptions::new(),
    )
    .await
    .unwrap();
    assert_eq!(jobs.discarded, 0, "{jobs:?}");
    assert_eq!(jobs.retried, 0, "{jobs:?}");
    for table in ["participant", "merge_move", "meeting_company"] {
        assert_eq!(
            w.count(&format!("SELECT count(*) FROM meetings.{table}"))
                .await,
            0,
            "meetings.{table} stays empty"
        );
    }
}

// ----------------------------------------------------------------------------- no widening

/// One caller of the REST surface: the credential and the personal-data classes it holds.
struct Probe {
    name: String,
    cred: Cred,
    classes: DataClassSet,
}

fn crm_person(name: &str, email: &str) -> wrapt_crm_api::CreatePerson {
    serde_json::from_value(
        json!({"full_name": name, "emails": [{"email": email, "primary": true}]}),
    )
    .unwrap()
}

/// A person the CRM creates, with its key and entity id.
async fn fresh(w: &World, tag: &str) -> (String, Uuid) {
    let crm = wrapt_app::modules::crm::service(&w.t.app.platform);
    let system = Ctx::system("rest.no-widening", w.t.clock.clone());
    let key = crm
        .create_person(
            &system,
            crm_person(
                &format!("Fresh {tag}"),
                &format!("fresh-{}@nowiden.example", tag.to_lowercase()),
            ),
        )
        .await
        .unwrap()
        .key;
    let id = id_of(&w.t, &key).await;
    (key, id)
}

/// The `P`/`C` keys of the DR5a world whose peek answers 200 for `cred`.
async fn peek_set(w: &World, cred: &Cred) -> BTreeSet<String> {
    let mut seen = BTreeSet::new();
    for key in KEYS.iter().filter(|k| k.starts_with(['P', 'C'])) {
        if w.rest(cred, "GET", &format!("/api/v1/directory/{key}"), None)
            .await
            .0
            == 200
        {
            seen.insert((*key).to_owned());
        }
    }
    seen
}

/// The keys whose content the `rest_refs` surface shows (`ref:<key>=<state>`).
fn refs_keys(visible: &BTreeSet<String>) -> BTreeSet<String> {
    visible
        .iter()
        .filter_map(|t| t.strip_prefix("ref:"))
        .filter_map(|t| t.split_once('='))
        // `restricted`: the caller sees that the record exists, not its content (a data class it
        // lacks), which is what the peek's 404 is.
        .filter(|(key, state)| key.starts_with(['P', 'C']) && *state != "restricted")
        .map(|(key, _)| key.to_owned())
        .collect()
}

/// ADR-0126 section 9: reading and merging through the Directory shows and does no more than the
/// CRM's own routes, for every grant shape of the DR5a matrix that can call REST. The agent shapes
/// have no REST access at all (an agent token reaches only the sandbox listener's `/mcp`), and
/// four shapes are in-process principals with no credential, so they are not probed here: the
/// matrix of `authz_equivalence` covers them.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn directory_rest_no_widening() {
    let w = World::new().await;
    let admin_shape = w
        .shapes
        .iter()
        .find(|s| s.name == "admin_session")
        .expect("the admin session shape");
    let admin_cx = w.cx(&admin_shape.principal);
    let merges = wrapt_app::modules::directory::merges(&w.t.app.platform);

    let mut probes = Vec::new();
    for shape in &w.shapes {
        match &shape.rest {
            Some(cred) => probes.push(Probe {
                name: shape.name.to_owned(),
                cred: cred.clone(),
                classes: effective_classes(&shape.principal),
            }),
            None => assert!(
                shape.name.starts_with("agent_")
                    || shape.name.starts_with("unscoped_")
                    || ["member_no_classes", "guest_listed_on_restricted"].contains(&shape.name),
                "{} has no REST credential",
                shape.name
            ),
        }
    }
    // Administrators the DR5a shapes do not have: one who administers the CRM module (its merge
    // route takes `crm:admin`), one who may only write it, one who may only read it.
    for (name, scopes) in [
        (
            "admin_pat_crm_admin",
            &[
                "crm:read",
                "crm:write",
                "crm:admin",
                "harness:admin",
                "dc:crm.pii",
            ][..],
        ),
        (
            "admin_pat_crm_write",
            &["crm:read", "crm:write", "harness:admin", "dc:crm.pii"][..],
        ),
        (
            "admin_pat_crm_read",
            &["crm:read", "harness:admin", "dc:crm.pii"][..],
        ),
    ] {
        let token =
            w.t.app
                .platform
                .identity
                .tokens()
                .create(
                    &support::session_cx(&w.t, MAYA, Role::Admin, 60),
                    CreatePat {
                        name: name.to_owned(),
                        scopes: Some(scopes.iter().map(|s| s.parse().unwrap()).collect()),
                        expires_in_days: Some(1),
                    },
                )
                .await
                .unwrap()
                .token;
        probes.push(Probe {
            name: name.to_owned(),
            cred: Cred::Pat(token),
            classes: DataClassSet::from_iter([DataClass::CrmPii]),
        });
    }
    assert!(probes.len() >= 10, "{} probes", probes.len());

    let mut shown_somewhere = false;
    let mut hidden_somewhere = false;
    let mut merged_by = Vec::new();
    for probe in &probes {
        let name = &probe.name;
        // 1. The records whose peek answers 200 are among the ones `/refs` shows (and equal).
        let peeked = peek_set(&w, &probe.cred).await;
        let refs = refs_keys(&w.rest_refs(&probe.cred).await.visible);
        assert!(
            peeked.is_subset(&refs),
            "{name}: the peek shows {peeked:?}, /refs only {refs:?}"
        );
        assert_eq!(peeked, refs, "{name}: the peek and /refs differ");

        // 2. No identifier value is shown whose current assertions' classes the caller lacks.
        for key in &peeked {
            let (status, peek) = w
                .rest(
                    &probe.cred,
                    "GET",
                    &format!("/api/v1/directory/{key}"),
                    None,
                )
                .await;
            assert_eq!(status, 200);
            for identifier in peek["identifiers"].as_array().unwrap() {
                let Some(value) = identifier["value"].as_str() else {
                    hidden_somewhere |= probe.name == "pat_crm_read_no_class";
                    continue;
                };
                let held: Vec<Option<String>> = sqlx::query_scalar(
                    "SELECT a.data_class FROM directory.identifier_assertion a \
                     JOIN directory.identifier i ON i.id = a.identifier_id \
                     WHERE i.entity_id = $1 AND i.value_norm = $2 AND a.valid_to IS NULL",
                )
                .bind(w.ids[key.as_str()])
                .bind(value)
                .fetch_all(w.t.test.admin())
                .await
                .unwrap();
                assert!(
                    !held.is_empty(),
                    "{name}: {key} shows a value nobody asserts"
                );
                assert!(
                    held.iter().any(|class| {
                        let class = class
                            .as_deref()
                            .map_or(Some(DataClass::CrmPii), |c| c.parse().ok());
                        class.is_some_and(|c| probe.classes.contains(c))
                    }),
                    "{name}: {key} shows a value whose classes {held:?} the caller lacks"
                );
                shown_somewhere |= probe.name == "pat_crm_read";
            }
        }

        // 3. The CRM's own merge route, on a pair of people made for this caller.
        let (loser, _) = fresh(&w, &format!("{name}-crm-l")).await;
        let (survivor, _) = fresh(&w, &format!("{name}-crm-s")).await;
        let (status, body) = w
            .rest(
                &probe.cred,
                "POST",
                &format!("/api/v1/people/{loser}:merge"),
                Some(json!({ "into": survivor })),
            )
            .await;
        let crm_ok = status == 200;
        if crm_ok {
            merged_by.push(name.clone());
        } else {
            assert!(
                [403, 404, 409, 428].contains(&status),
                "{name}: the CRM merge answered {status}: {body}"
            );
        }

        // The Directory's merge, on its own pair.
        let (loser, _) = fresh(&w, &format!("{name}-dir-l")).await;
        let (survivor, _) = fresh(&w, &format!("{name}-dir-s")).await;
        let (status, body) = w
            .rest(
                &probe.cred,
                "POST",
                &format!("/api/v1/directory/{survivor}:merge"),
                Some(json!({ "from": loser })),
            )
            .await;
        assert_eq!(
            status == 200,
            crm_ok,
            "{name}: `:merge` answered {status} ({body}) where the CRM's merge answered {crm_ok}"
        );
        if !crm_ok {
            assert!([403, 404].contains(&status), "{name}: {status}: {body}");
        }

        // The undo, on a merge an administrator made.
        let (loser, loser_id) = fresh(&w, &format!("{name}-undo-l")).await;
        let (survivor, survivor_id) = fresh(&w, &format!("{name}-undo-s")).await;
        let done = merges
            .merge_person(&admin_cx, loser_id, survivor_id)
            .await
            .unwrap();
        let (status, body) = w
            .rest(
                &probe.cred,
                "POST",
                &format!("/api/v1/directory/{survivor}:unmerge"),
                Some(json!({ "merge_id": done.merge_record })),
            )
            .await;
        assert_eq!(
            status == 200,
            crm_ok,
            "{name}: `:unmerge` answered {status} ({body}) where the CRM's merge answered {crm_ok}"
        );
        if !crm_ok {
            assert!([403, 404].contains(&status), "{name}: {status}: {body}");
        }
        let _ = loser;

        // The candidates (a read for administrators) of a record the caller reads. The two extra
        // administrators are not DR5a shapes; the candidates are a read, so only the shapes of the
        // matrix are held to the CRM's merge.
        if !probe.name.starts_with("admin_pat_") {
            let (status, body) = w
                .rest(&probe.cred, "GET", "/api/v1/directory/P-1/candidates", None)
                .await;
            assert_eq!(
                status == 200,
                crm_ok && peeked.contains("P-1"),
                "{name}: `/candidates` answered {status} ({body}) where the CRM's merge answered {crm_ok}"
            );
        }
    }
    assert!(shown_somewhere, "a caller with the class sees a value");
    assert!(
        hidden_somewhere,
        "a caller without the class sees a hidden value"
    );
    assert!(
        merged_by.contains(&"admin_session".to_owned())
            && merged_by.contains(&"admin_pat_crm_admin".to_owned())
            && !merged_by.contains(&"admin_pat_crm_write".to_owned())
            && !merged_by.contains(&"member_session".to_owned()),
        "the CRM's merge is for administrators: {merged_by:?}"
    );
}

const PII: &str = "dc:crm.pii";

impl Peek {
    /// A person Web alone knows.
    async fn visitor(&self, email: &str) -> (String, Uuid) {
        let id = self.w.web_person("web-analytics", email).await;
        (key_of(&self.w, id).await, id)
    }

    /// Whether the merge of `from` into `survivor` and the undo of `record`, addressed by
    /// `undone`, are open to `token`; a refusal is a 403 or a 404.
    async fn may(
        &self,
        token: &str,
        survivor: &str,
        from: &str,
        undo: (&str, Uuid),
    ) -> (bool, bool) {
        let merge = self.merge(token, survivor, from).await;
        let unmerge = self.unmerge(token, undo.0, undo.1).await;
        for (status, body) in [&merge, &unmerge] {
            assert!([200, 403, 404].contains(status), "{status}: {body}");
        }
        (merge.0 == 200, unmerge.0 == 200)
    }
}

/// With the CRM off, an administrator of the plugin that knows both people merges them and undoes
/// it; the CRM's own part follows when it is on again.
#[tokio::test]
async fn an_admin_merges_and_undoes_without_the_crm() {
    let p = peek_world().await;
    let (loser, _) = p.visitor("wes@one.example").await;
    let (survivor, _) = p.visitor("wes@two.example").await;
    let (known, known_id) = p.w.person("Kim Known", "kim@known.example").await;
    p.states(known_id, "web-analytics", None).await;
    let admin = p
        .token(
            MAYA,
            Role::Admin,
            &["web:read", "web:write", "web:admin", "harness:admin", PII],
        )
        .await;
    force_state(&p.w.t, "crm", PluginState::Disabled).await;
    assert_eq!(p.ok(&admin, &survivor).await["can_merge"], true);
    let record = p.merged(&admin, &survivor, &loser).await;
    let (status, body) = p.unmerge(&admin, &survivor, record).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(p.status_of(&admin, &loser).await, "active");
    // A contact the CRM knows too, merged away while the CRM is off, and back.
    let record = p.merged(&admin, &survivor, &known).await;
    force_state(&p.w.t, "crm", PluginState::Enabled).await;
    p.w.drain().await;
    let (status, body) = p.unmerge(&admin, &survivor, record).await;
    assert_eq!(status, 200, "{body}");
    p.w.drain().await;
    let row = "SELECT count(*) FROM crm.person WHERE status = 'active' AND number = ";
    let number = known.trim_start_matches("P-");
    assert_eq!(p.w.count(&format!("{row}{number}")).await, 1);
}

/// Each of the two records needs an opener whose module the caller administers. The one that
/// stays took over what Web states about the other, so Web's administrator may undo the merge.
#[tokio::test]
async fn a_merge_needs_an_opener_with_admin_on_both_records() {
    let p = peek_world().await;
    let read = ["crm:read", "web:read", "harness:admin", PII];
    for (n, (admin_of, merge, undo)) in [
        (&["crm:write", "crm:admin"][..], false, false),
        (&["web:write", "web:admin"][..], false, true),
        (&["crm:write", "web:write"][..], false, false),
        (&["crm:admin", "web:write"][..], false, false),
        (&["crm:admin", "web:admin"][..], true, true),
    ]
    .into_iter()
    .enumerate()
    {
        let (known, _) = p.w.person("Cora Crm", &format!("cora@{n}.example")).await;
        let (visitor, _) = p.visitor(&format!("wes@{n}.example")).await;
        let (made, made_id) = p.w.person("Mia Made", &format!("mia@{n}.example")).await;
        let (_, gone_id) = p.visitor(&format!("gus@{n}.example")).await;
        let done =
            p.w.merges()
                .merge_person(&p.w.admin, gone_id, made_id)
                .await
                .unwrap();
        let scopes = [&read[..], admin_of].concat();
        let token = p.token(MAYA, Role::Admin, &scopes).await;
        assert_eq!(
            p.ok(&token, &known).await["can_merge"],
            admin_of.contains(&"crm:admin")
        );
        assert_eq!(
            p.may(&token, &known, &visitor, (&made, done.merge_record))
                .await,
            (merge, undo),
            "{admin_of:?}"
        );
    }
}

/// Whoever may merge two records may undo it at once: the merge moved what Web states about the
/// one that went, and that one still opens through what opened it before. Without the graph's
/// copy only its sources are left to judge it by.
#[tokio::test]
async fn the_one_who_merged_undoes_with_the_same_rights() {
    let p = peek_world().await;
    let web = [
        "web:read",
        "web:write",
        "web:admin",
        "harness:admin",
        "dc:analytics.pii",
    ];
    let admin = p.token(MAYA, Role::Admin, &web).await;
    let (loser, loser_id) = p.w.person("Lena Loser", "lena@undo.example").await;
    let (survivor, survivor_id) = p.w.person("Sam Survivor", "sam@undo.example").await;
    for id in [loser_id, survivor_id] {
        p.states(id, "web-analytics", Some("analytics.pii")).await;
    }
    let before = copy(&p.w, loser_id).await;
    let record = p.merged(&admin, &survivor, &loser).await;
    assert_eq!(p.status_of(&admin, &loser).await, "merged");
    let tell = async |openers: Option<Vec<String>>| {
        sqlx::query("UPDATE graph.entity SET openers = $2 WHERE id = $1")
            .bind(loser_id)
            .bind(openers)
            .execute(p.w.t.test.admin())
            .await
            .unwrap();
    };
    tell(None).await;
    let (status, body) = p.unmerge(&admin, &survivor, record).await;
    assert_eq!(status, 403, "{body}");
    tell(before.clone()).await;
    let (status, body) = p.unmerge(&admin, &survivor, record).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(p.status_of(&admin, &loser).await, "active");
    assert_eq!(copy(&p.w, loser_id).await, before);
}

/// The same grants that open everything never merge for an agent, and an administrator's token
/// of another plugin does not reach the contact at all.
#[tokio::test]
async fn agents_and_tokens_of_other_plugins_never_merge() {
    use wrapt_core::principal::{Principal, PrincipalKind};
    let p = peek_world().await;
    let (loser, loser_id) = p.visitor("wes@one.example").await;
    let (survivor, survivor_id) = p.visitor("wes@two.example").await;
    let tasks = p
        .token(
            MAYA,
            Role::Admin,
            &[
                "tasks:read",
                "tasks:write",
                "tasks:admin",
                "harness:admin",
                PII,
            ],
        )
        .await;
    let (status, body) = p.merge(&tasks, &survivor, &loser).await;
    assert!([403, 404].contains(&status), "{status}: {body}");
    let as_kind = |kind| {
        let mut principal =
            Principal::new(MAYA, Role::Admin, kind).with_data_classes(DataClassSet::ALL);
        principal.sources_off = Some(Vec::new());
        let clock = p.w.t.app.platform.clock.clone();
        Ctx::builder(
            wrapt_core::Actor::User { user_id: MAYA },
            principal.with_auth_time(clock.now()),
            clock,
        )
        .build()
        .unwrap()
    };
    let merges = p.w.merges();
    let agent = as_kind(PrincipalKind::Agent);
    assert_eq!(
        merges.merge_person(&agent, loser_id, survivor_id).await,
        Err(wrapt_directory_api::DirectoryError::Forbidden)
    );
    let person = as_kind(PrincipalKind::Session);
    let done = merges
        .merge_person(&person, loser_id, survivor_id)
        .await
        .unwrap();
    assert_eq!(
        merges.unmerge(&agent, done.merge_record).await.unwrap_err(),
        wrapt_directory_api::DirectoryError::Forbidden
    );
}
