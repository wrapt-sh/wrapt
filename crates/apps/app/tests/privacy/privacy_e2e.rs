//! An erasure end to end through the composed app (SV7 G8, plan section 5 G8 item 1): Rowan Vale
//! is seeded across the modules, an admin opens an erasure request over REST, verifies it, the
//! jobs run until the request completes, and then every text-like column of every table of every
//! schema is scanned for the subject's email, name and handle. An access request for another
//! person then produces an export with a section from every handler that found data. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::{Value, json};
use support::body_json;
use support::people::{
    Person, call, fetch, leaks, login, needle, ok, person, scopeguard, start_leader,
};
use support::privacy::PrivacyApi;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::Role;
use wrapt_http::HttpApp;
use wrapt_privacy_api::LegalHolds;
use wrapt_privacy_api::{PrivacyCtx, SubjectIdentifiers, SubjectKind};

const REQUESTS: &str = "/api/v1/admin/privacy/requests";

const ROWAN_EMAIL: &str = "rowan.vale@wrapt.example";
const ROWAN_NAME: &str = "Rowan Vale";
const ROWAN_HANDLE: &str = "@rowan";
const IVO_EMAIL: &str = "ivo.marsh@wrapt.example";

/// Creates the content of `who` in Tasks, the Shell, Notes and Boards, text naming `about`.
struct Seeded {
    shared_note: String,
    private_note: Value,
}

async fn seed_content(
    app: &HttpApp,
    author: &Person,
    other: &Person,
    space: &Value,
    about: (&str, &str, &str),
) -> Seeded {
    let (email, name, handle) = about;
    // Tasks: one created by the subject, one by someone else that names them.
    let own = ok(
        app,
        author,
        "POST",
        "/api/v1/tasks",
        json!({
            "title": format!("{name} onboarding"),
            "description_md": format!("Contact {name} at {email} ({handle})."),
            "assignee_id": author.id,
        }),
        201,
    )
    .await;
    let own_key = own["key"].as_str().unwrap().to_owned();
    let about_them = ok(
        app,
        other,
        "POST",
        "/api/v1/tasks",
        json!({
            "title": format!("Ask {name} about the launch"),
            "description_md": format!("{handle} owns the checklist; mail {email}."),
        }),
        201,
    )
    .await;
    let about_key = about_them["key"].as_str().unwrap().to_owned();
    // Comments: one by the subject, one that mentions them (an Inbox item for them).
    ok(
        app,
        author,
        "POST",
        "/api/v1/comments",
        json!({"subject": own_key, "body_md": format!("Signed off by {name}, {email}")}),
        201,
    )
    .await;
    ok(
        app,
        other,
        "POST",
        "/api/v1/comments",
        json!({"subject": about_key, "body_md": format!("Please look, {handle} ({name})")}),
        201,
    )
    .await;

    // Notes: a private page of the subject and a shared page of someone else that names them.
    let spaces = call(app, author, "GET", "/api/v1/notes/spaces", None)
        .await
        .1;
    let private = spaces["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["kind"] == "private")
        .expect("a private space")["id"]
        .clone();
    let private_page = ok(
        app,
        author,
        "POST",
        "/api/v1/notes",
        json!({
            "space_id": private,
            "title": format!("{name} private notes"),
            "markdown": format!("# Mine\n\n{name} {email} {handle}\n"),
        }),
        201,
    )
    .await;
    let shared = ok(
        app,
        other,
        "POST",
        "/api/v1/notes",
        json!({
            "space_id": space["id"],
            "title": format!("Call {name} back"),
            "markdown": format!("# Plan\n\n{name} will review. Write to {email} or ping {handle}.\n\nThe second block stays.\n"),
        }),
        201,
    )
    .await;
    // Boards: a board the subject created, titled and described with their identifiers.
    ok(
        app,
        author,
        "POST",
        "/api/v1/boards",
        json!({
            "title": format!("{name} planning board"),
            "description": format!("Owner {name} ({email}, {handle})"),
        }),
        201,
    )
    .await;
    Seeded {
        shared_note: shared["key"].as_str().unwrap().to_owned(),
        private_note: private_page,
    }
}

/// The id of a user's row, for the SQL seeds.
fn uid(p: &Person) -> Uuid {
    p.id.as_uuid()
}

/// Seeds the stores that have no REST path in a test app (a sandbox, a provider, a mailbox): each
/// row is what the module's own code would have written, text naming the subject.
async fn seed_stores(
    p: &PrivacyApi,
    app: &HttpApp,
    subject: &Person,
    other: &Person,
    about: (&str, &str, &str),
    private_note: &Value,
) {
    let (email, name, handle) = about;
    let admin = p.t().test.admin();
    let at = wrapt_core::time::Clock::now(&*p.t().clock);
    let via = json!({"type": "user", "user_id": uid(subject)});

    // Platform: a session and an audit entry with network data, an activity row, a graph title,
    // a pending job and a stored response.
    sqlx::query(
        "INSERT INTO identity.session (id, id_hash, user_id, created_at, last_seen_at, idle_expires_at,
             expires_at, csrf_secret, ip, user_agent, sign_in_method)
         VALUES ($1, $2, $3, now(), now(), now() + interval '1 day', now() + interval '1 day',
             '\\x01', '203.0.113.7', $4, 'dev')",
    )
    .bind(Uuid::now_v7())
    .bind(Uuid::now_v7().as_bytes().to_vec())
    .bind(uid(subject))
    .bind(format!("Fictional/1.0 ({email})"))
    .execute(admin)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO audit.entry (id, occurred_at, category, action, actor, actor_user_id, outcome, ip, user_agent)
         VALUES ($1, now(), 'security', 'sign_in', '{}', $2, 'success', '203.0.113.7', 'Fictional/1.0')",
    )
    .bind(Uuid::now_v7())
    .bind(uid(subject))
    .execute(admin)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO events.activity (id, event_id, occurred_at, subject_id, subject_ref, actor, actor_user_id,
             kind, data, summary, visibility, acl_principals)
         VALUES ($1, $2, now(), $2, 'T-1', '{}', $3, 'tasks.task.updated', $4, $5, 'org', '{}')",
    )
    .bind(Uuid::now_v7())
    .bind(Uuid::now_v7())
    .bind(uid(subject))
    .bind(json!({"by": email}))
    .bind(format!("{name} moved T-1 to Done"))
    .execute(admin)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO graph.entity (id, external_key, module, entity_type, title, visibility)
         VALUES ($1, $2, 'fx', 'thing', $3, 'org')",
    )
    .bind(Uuid::now_v7())
    // The external key is an identifier a module chose, never text typed by a person.
    .bind(format!("fx:{}", Uuid::now_v7()))
    .bind(format!("Notes from {name}"))
    .execute(admin)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO jobs.queue (name, max_concurrency, paused, updated_at)
         VALUES ('fx_hold', 1, true, now()) ON CONFLICT DO NOTHING",
    )
    .execute(admin)
    .await
    .unwrap();
    let job = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO jobs.job (id, queue, kind, args, state, run_at, actor, correlation_id, created_at, updated_at)
         VALUES ($1, 'fx_hold', 'fx.never', $2, 'available', $3, '{}', $1, $3, $3)",
    )
    .bind(job)
    .bind(json!({"to": email, "keep": 7}))
    .bind(at)
    .execute(admin)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO api.idempotency (principal_id, key, method, path, request_hash, state, attempt,
             access_fingerprint, status, response, created_at, updated_at, expires_at)
         VALUES ($1, $2, 'POST', '/api/v1/things', '\\x01', 'completed', $1, 'fp', 200,
             $3, now(), now(), now() + interval '1 day')",
    )
    .bind(Uuid::now_v7())
    .bind(format!("{handle}-key"))
    .bind(json!({"headers": {}, "body": {"owner": email}, "omitted": false}))
    .execute(admin)
    .await
    .unwrap();

    // Mail: a message to them, and one they asked for to somebody else.
    let sender = &p.t().app.platform.mail;
    let cx = support::session_cx(p.t(), support::MAYA, Role::Admin, 60);
    for (to, who, key) in [
        (email, name, "welcome"),
        ("pia.lund@wrapt.example", "Pia Lund", "asked"),
    ] {
        let message = wrapt_mail_api::EmailMessage::new(
            wrapt_mail_api::Mailbox::new(to, Some(who)).unwrap(),
            format!("Welcome {name}"),
            format!("Hello {name}, we wrote to {email} ({handle})."),
            None,
            "privacy.e2e".to_owned(),
            format!("{key}:{}", Uuid::now_v7()),
        )
        .unwrap();
        wrapt_mail_api::EmailSender::enqueue(sender, &cx, message)
            .await
            .unwrap();
    }

    // Files: an attachment of their private page, named after them.
    let note_id: Uuid = private_note["id"].as_str().unwrap().parse().unwrap();
    let file = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO files.object (id, bucket, key, owner_ref, owner_id, owner_prefix, purpose,
            filename, content_type, size_bytes, status, created_by, created_at, updated_at, ready_at)
         VALUES ($1, 'fictional-bucket', $2, $3, $4, $5, 'attachment', $6, 'application/pdf',
            10, 'ready', $7, now(), now(), now())",
    )
    .bind(file)
    .bind(format!("notes/note/{note_id}/{file}/v1"))
    .bind(private_note["key"].as_str().unwrap())
    .bind(note_id)
    .bind(format!("notes/note/{note_id}/"))
    .bind(format!("{name} CV.pdf"))
    .bind(uid(subject))
    .execute(admin)
    .await
    .unwrap();

    // Integrations: their own connection to a provider, with their name.
    sqlx::query(
        "INSERT INTO integrations.connection (id, provider, scope_kind, owner_user_id, external_account_id,
            display_name, status, config, created_by, created_at, updated_at)
         VALUES ($1, 'mine', 'user', $2, $3, $4, 'active', $5, $2, now(), now())",
    )
    .bind(Uuid::now_v7())
    .bind(uid(subject))
    .bind(format!("acct-{handle}"))
    .bind(format!("{name} ({email})"))
    .bind(json!({"account_id": handle}))
    .execute(admin)
    .await
    .unwrap();

    // AI: a call and a batch on their behalf (ids only).
    sqlx::query(
        "INSERT INTO ai.call (id, created_at, route, prompt_id, prompt_version, model, provider, lane, kind,
             actor, on_behalf_of, subject_ref, input_refs, data_classes, outcome)
         VALUES ($1, now(), 'tasks.answer', 'tasks.answer', 1, 'opus', 'anthropic', 'interactive', 'call',
             $2, $3, 'T-1', $4, $5, 'succeeded')",
    )
    .bind(Uuid::now_v7())
    .bind(json!({"type": "user", "user_id": uid(subject)}))
    .bind(uid(subject))
    .bind(vec!["T-1".to_owned()])
    .bind(Vec::<String>::new())
    .execute(admin)
    .await
    .unwrap();

    // Threads: a thread they own and one of someone else that quotes them.
    let mut threads = Vec::new();
    for (n, owner, title) in [
        (1_i64, subject, format!("Prepare for {name}")),
        (2_i64, other, format!("Investigate {handle}'s report")),
    ] {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO threads.thread (id, number, created_by, updated_by, created_via, updated_via,
                title, goal, owner_id, status, agent, model, context_text, result, failure_detail,
                platform_project_id)
             VALUES ($1, $2, $3, $3, $4, $4, $5, $6, $3, 'done', 'claude', 'opus', $7, $8, NULL,
                '01930000-0000-7000-8000-00000000de01')",
        )
        .bind(id)
        .bind(n)
        .bind(uid(owner))
        .bind(&via)
        .bind(&title)
        .bind(format!("Write to {email}"))
        .bind(format!("Context: {name}"))
        .bind(format!("{name} agreed"))
        .execute(admin)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, visibility)
             VALUES ($1, 'TH', $2, 'threads', 'thread', $3, 'org')",
        )
        .bind(id)
        .bind(n)
        .bind(&title)
        .execute(admin)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO threads.event (thread_id, seq, at, generation, origin, kind, actor, payload, event_id)
             VALUES ($1, 1, $2, 1, 'chat', 'message.user', $3, $4, $5)",
        )
        .bind(id)
        .bind(at)
        .bind(json!({"name": name}))
        .bind(json!({"text": format!("Ask {name} ({email}) {handle}"), "n": 3}))
        .bind(Uuid::now_v7())
        .execute(admin)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO threads.event_blob (id, thread_id, seq, field, content, bytes, created_at)
             VALUES ($1, $2, 1, 'output', $3, $4, $5)",
        )
        .bind(Uuid::now_v7())
        .bind(id)
        .bind(format!("output for {name}").as_bytes())
        .bind(i64::try_from(format!("output for {name}").len()).unwrap())
        .bind(at)
        .execute(admin)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO threads.driver_command (thread_id, seq, generation, kind, payload, created_at)
             VALUES ($1, 1, 1, 'send', $2, $3)",
        )
        .bind(id)
        .bind(json!({"text": format!("tell {handle}")}))
        .bind(at)
        .execute(admin)
        .await
        .unwrap();
        threads.push(id);
    }

    // Loops: a loop that names them, with a run, an event and an output.
    let made = ok(
        app,
        other,
        "POST",
        "/api/v1/loops",
        json!({
            "name": format!("Digest for {name}"),
            "definition": {"instructions": format!("Send the digest to {email}.")}
        }),
        201,
    )
    .await;
    let loop_key = made["loop"]["key"].as_str().unwrap().to_owned();
    let loop_id: Uuid = sqlx::query_scalar("SELECT id FROM loops.loop WHERE number = $1")
        .bind(loop_key.trim_start_matches("L-").parse::<i64>().unwrap())
        .fetch_one(admin)
        .await
        .unwrap();
    let version: Uuid =
        sqlx::query_scalar("SELECT id FROM loops.loop_version WHERE loop_id = $1 LIMIT 1")
            .bind(loop_id)
            .fetch_one(admin)
            .await
            .unwrap();
    let run = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO loops.run (id, loop_id, loop_version_id, number, trigger_kind, trigger_key,
             status, queued_at, finished_at, summary, result, error_message, requested_by, project_id)
         SELECT $1, $2, $3, 1, 'manual', $4, 'failed', $5, $5, $6, $7, $8, $9, project_id
         FROM loops.loop WHERE id = $2",
    )
    .bind(run)
    .bind(loop_id)
    .bind(version)
    .bind(format!("run-{run}"))
    .bind(at)
    .bind(format!("Sent to {name}"))
    .bind(json!({"to": email}))
    .bind(format!("{handle} bounced"))
    .bind(uid(subject))
    .execute(admin)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO loops.run_event (run_id, seq, at, kind, payload) VALUES ($1, 1, $2, 'step', $3)",
    )
    .bind(run)
    .bind(at)
    .bind(json!({"text": format!("mailing {email}")}))
    .execute(admin)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO loops.output (id, run_id, kind, idempotency_key, state, preview, edit_diff, created_at, updated_at)
         VALUES ($1, $2, 'run_report', $3, 'recorded', $4, $5, $6, $6)",
    )
    .bind(Uuid::now_v7())
    .bind(run)
    .bind(format!("key-{run}"))
    .bind(json!({"text": format!("Report for {name}")}))
    .bind(json!({"diff": format!("-{handle}")}))
    .bind(at)
    .execute(admin)
    .await
    .unwrap();

    // The shell: a proposal whose text names them, their saved view and preferences.
    let target = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO shell.proposal (id, number, kind, class, target_ref, target_id, target_module, payload,
             rationale_md, source_ref, proposer, created_by, submitted, idempotency_key, state, reviewers,
             expires_at, visibility, acl_principals)
         VALUES ($1, 1, 'task.update', 'entity_patch', 'T-1', $2, 'tasks', $3, $4, 'agent:fx', '{}', $5,
             '{}', 'k-1', 'pending', '{}', now() + interval '1 day', 'org', '{}')",
    )
    .bind(Uuid::now_v7())
    .bind(target)
    .bind(json!({"title": format!("Call {name}"), "nested": {"emails": [email]}}))
    .bind(format!("Because {handle} asked"))
    .bind(uid(other))
    .execute(admin)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO shell.proposal_transition (proposal_id, seq, from_state, to_state, actor, at, note)
         SELECT id, 1, 'pending', 'pending', '{}', now(), $1 FROM shell.proposal LIMIT 1",
    )
    .bind(format!("Reviewed with {name}"))
    .execute(admin)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO shell.saved_view (id, collection, owner_id, name, query)
         VALUES ($1, 'tasks', $2, $3, '{}')",
    )
    .bind(Uuid::now_v7())
    .bind(uid(subject))
    .bind(format!("{name}'s open work"))
    .execute(admin)
    .await
    .unwrap();
    sqlx::query("INSERT INTO shell.user_pref (user_id, theme) VALUES ($1, 'dark')")
        .bind(uid(subject))
        .execute(admin)
        .await
        .unwrap();
    let _ = threads;
}

/// Rowan as a CRM person (through the CRM's REST API; personal fields need the `crm.pii` grant).
async fn seed_crm_person(p: &PrivacyApi, app: &HttpApp, admin: &Person) {
    p.t()
        .app
        .platform
        .identity
        .grant_data_class(
            &support::session_cx(p.t(), support::MAYA, Role::Admin, 60),
            wrapt_identity::GrantTarget::User(support::MAYA),
            wrapt_core::principal::DataClass::CrmPii,
            "support",
            None,
        )
        .await
        .unwrap();
    ok(
        app,
        admin,
        "POST",
        "/api/v1/people",
        json!({"full_name": ROWAN_NAME, "emails": [{"email": ROWAN_EMAIL}], "phone": "+1 555 010 4242"}),
        201,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_erased_person_leaves_no_trace_in_any_table_and_an_access_request_exports_the_rest() {
    let p = PrivacyApi::new().await;
    let (http, stop) = start_leader(&p);
    let _guard = scopeguard(stop);
    let rowan_id = UserId::new();
    let rowan = person(&p, rowan_id, ROWAN_EMAIL, ROWAN_HANDLE, ROWAN_NAME).await;
    let ivo = person(&p, UserId::new(), IVO_EMAIL, "@ivo", "Ivo Marsh").await;
    let admin = login(&p, support::MAYA).await;
    let space = ok(
        &http,
        &admin,
        "POST",
        "/api/v1/notes/spaces",
        json!({"name": "Product", "kind": "workspace"}),
        201,
    )
    .await;
    let rowan_seed = seed_content(
        &http,
        &rowan,
        &ivo,
        &space,
        (ROWAN_EMAIL, ROWAN_NAME, ROWAN_HANDLE),
    )
    .await;
    seed_stores(
        &p,
        &http,
        &rowan,
        &ivo,
        (ROWAN_EMAIL, ROWAN_NAME, ROWAN_HANDLE),
        &rowan_seed.private_note,
    )
    .await;
    seed_crm_person(&p, &http, &admin).await;
    // Ivo's own content, for the access export.
    let ivo_other = person(
        &p,
        UserId::new(),
        "pia.lund@wrapt.example",
        "@pia",
        "Pia Lund",
    )
    .await;
    seed_content(
        &http,
        &ivo,
        &ivo_other,
        &space,
        (IVO_EMAIL, "Ivo Marsh", "@ivo"),
    )
    .await;

    // The consumers and jobs of the seeding (projections, notifications, the search index) run
    // first.
    for _ in 0..3 {
        wrapt_testkit::events::drain(&p.t().app.platform.events, &p.t().app.platform.db)
            .await
            .unwrap();
        p.drain().await;
    }
    // Pages edited a minute ago are not rewritten (retryable): let the day pass, then sign the
    // admin in again so the step-up is fresh.
    // The page check reads the database clock, which the manual clock does not move: the pages
    // were last edited a day ago.
    sqlx::query("UPDATE notes.doc_update SET created_at = now() - interval '1 day'")
        .execute(p.t().test.admin())
        .await
        .unwrap();
    p.advance_days(2);

    let pattern = needle(ROWAN_EMAIL, ROWAN_NAME, ROWAN_HANDLE);
    let before = leaks(&p, &pattern).await;
    // The scan sees the seeds: every module holds the subject's text before the erasure.
    for schema in [
        "api",
        "crm",
        "events",
        "files",
        "graph",
        "identity",
        "integrations",
        "jobs",
        "loops",
        "mail",
        "notes",
        "search",
        "shell",
        "tasks",
        "threads",
    ] {
        assert!(
            before.iter().any(|l| l.starts_with(&format!("{schema}."))),
            "the seeding put nothing of the subject into `{schema}`: {before:?}"
        );
    }

    let maya = support::settings::Browser::login(p.t(), &p.api.app, support::MAYA).await;
    let made = {
        let response = support::send(
            &p.api.app,
            maya.request(
                "POST",
                REQUESTS,
                Some(json!({
                    "request_type": "erasure",
                    "subject_kind": "staff",
                    "erase_mode": "delete",
                    "identifiers": {
                        "emails": [ROWAN_EMAIL],
                        "names": [ROWAN_NAME],
                        "handles": [ROWAN_HANDLE],
                    },
                    "notes": format!("Asked by {ROWAN_NAME} <{ROWAN_EMAIL}> ({ROWAN_HANDLE})"),
                })),
            ),
            None,
        )
        .await;
        assert_eq!(response.status().as_u16(), 200);
        body_json(response).await
    };
    let id = made["id"].as_str().unwrap().to_owned();
    let verify = format!("{REQUESTS}/{id}:verify");
    let response = support::send(&p.api.app, maya.request("POST", &verify, None), None).await;
    assert_eq!(response.status().as_u16(), 200);
    let verified = body_json(response).await;
    assert_eq!(verified["request"]["status"], "verified", "{verified}");

    // Drain until the request completes; a retryable task waits for the clock.
    let mut status = String::new();
    let mut detail = Value::Null;
    for _ in 0..8 {
        p.drain().await;
        let who = login(&p, support::MAYA).await;
        detail = fetch(&p, &who, &format!("{REQUESTS}/{id}")).await;
        status = detail["request"]["status"].as_str().unwrap().to_owned();
        if status == "completed" {
            break;
        }
        p.advance_days(1);
    }
    let tasks = detail["tasks"].to_string();
    assert_eq!(status, "completed", "the erasure completes: {tasks}");

    let after = leaks(&p, &pattern).await;
    assert!(
        after.is_empty(),
        "the subject's data remains:\n{}",
        after.join("\n")
    );

    // Notes' documents read through Notes show nothing of them either, and the rest stays.
    let reader = login(&p, support::MAYA).await;
    let content = fetch(
        &p,
        &reader,
        &format!("/api/v1/notes/{}/content", rowan_seed.shared_note),
    )
    .await;
    let text = content.to_string().to_lowercase();
    assert!(
        !text.contains("rowan vale") && !text.contains(ROWAN_EMAIL) && !text.contains("@rowan"),
        "{content}"
    );
    assert!(text.contains("the second block stays"), "{content}");
    let page = fetch(
        &p,
        &reader,
        &format!("/api/v1/notes/{}", rowan_seed.shared_note),
    )
    .await;
    assert_eq!(page["title"], "Call [erased] back", "{page}");
    // The private page is gone with its space.
    let (status, _) = call(
        &p.api.app,
        &reader,
        "GET",
        &format!(
            "/api/v1/notes/{}",
            rowan_seed.private_note["key"].as_str().unwrap()
        ),
        None,
    )
    .await;
    assert_eq!(status, 404);
    // Ivo's own work was not touched.
    let kept: i64 =
        sqlx::query_scalar("SELECT count(*) FROM tasks.task WHERE title LIKE 'Ivo Marsh%'")
            .fetch_one(p.t().test.admin())
            .await
            .unwrap();
    assert_eq!(kept, 1);

    // An access request for Ivo Marsh: an export with a section from every handler that found
    // data about him.
    let admin = login(&p, support::MAYA).await;
    let (status, made) = call(
        &p.api.app,
        &admin,
        "POST",
        REQUESTS,
        Some(json!({
            "request_type": "access",
            "subject_kind": "staff",
            "identifiers": {"emails": [IVO_EMAIL], "names": ["Ivo Marsh"], "handles": ["@ivo"]},
        })),
    )
    .await;
    assert_eq!(status, 200, "{made}");
    let id = made["id"].as_str().unwrap().to_owned();
    let (status, verified) = call(
        &p.api.app,
        &admin,
        "POST",
        &format!("{REQUESTS}:verify").replace(REQUESTS, &format!("{REQUESTS}/{id}")),
        None,
    )
    .await;
    assert_eq!(status, 200, "{verified}");
    p.drain().await;
    let admin = login(&p, support::MAYA).await;
    let detail = fetch(&p, &admin, &format!("{REQUESTS}/{id}")).await;
    assert_eq!(detail["request"]["status"], "completed", "{detail}");
    let export = fetch(&p, &admin, &format!("{REQUESTS}/{id}/export")).await;

    // What each handler finds about Ivo, asked directly as the system.
    let mut ivo_ids = SubjectIdentifiers::new(SubjectKind::Staff);
    ivo_ids.emails = vec![IVO_EMAIL.to_owned()];
    ivo_ids.names = vec!["Ivo Marsh".to_owned()];
    ivo_ids.handles = vec!["@ivo".to_owned()];
    ivo_ids.user_ids = vec![uid(&ivo)];
    let clock: std::sync::Arc<dyn wrapt_core::time::Clock> = p.t().clock.clone();
    let registry = p.t().app.platform.privacy.registry().unwrap();
    let mut with_data = Vec::new();
    for entry in registry.entries() {
        let Some(handler) = &entry.handler else {
            continue;
        };
        let cx = PrivacyCtx::system(
            entry.module,
            clock.clone(),
            LegalHolds::empty(),
            // As the export ran: the request being served is not among its own findings.
            Some(id.parse().unwrap()),
        );
        let found = handler.find(&cx, &ivo_ids).await.unwrap();
        if found.iter().any(|f| f.count > 0) {
            with_data.push(entry.module);
        }
    }
    for module in ["identity", "tasks", "notes", "shell", "boards"] {
        assert!(
            with_data.contains(&module),
            "{module} found nothing: {with_data:?}"
        );
    }
    let exported: Vec<(&str, usize)> = export["modules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| {
            let rows = m["sections"].as_array().map_or(0, |s| {
                s.iter()
                    .map(|x| x["rows"].as_array().map_or(0, Vec::len))
                    .sum()
            });
            (m["module"].as_str().unwrap(), rows)
        })
        .collect();
    let withheld = export["withheld"].to_string();
    for module in &with_data {
        let rows = exported.iter().find(|(m, _)| m == module).map(|(_, n)| *n);
        // The derived stores (copies, titles, queues, replay rows) export nothing by design: the
        // source stores export the data they were made from.
        let derived = matches!(*module, "api" | "graph" | "jobs" | "search");
        assert!(
            derived
                || rows.is_some_and(|n| n > 0)
                || withheld.contains(&format!("\"module\":\"{module}\"")),
            "no export section from `{module}`: {exported:?} withheld {withheld}"
        );
    }
}
