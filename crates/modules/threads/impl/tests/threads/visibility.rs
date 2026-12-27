//! The visibility rules of plan threads-ux-v2 D5 (THR-FR-61, 62; ADR-0009; review findings 1
//! and 2): one ACL function, a class set that is never lowered, members who hold every class,
//! and a per-request class check on every read path, so a narrowed token or a lost class stops
//! reading at once, finished threads included.

use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::principal::{DataClass, Principal};
use wrapt_threads::sandbox;
use wrapt_threads_api::internal::StepReport;
use wrapt_threads_api::{
    AddContext, AddMember, FinishThread, ListThreads, MemberRole, StepState, ThreadPatch,
    ThreadsError,
};

use super::stream::{batch, ev};
use super::support::http::{Api, narrow_pat};
use super::support::*;

const BOTH: [DataClass; 2] = [DataClass::Revenue, DataClass::CrmPii];

pub(crate) fn ann(fx: &Fx) -> wrapt_core::Ctx {
    fx.cx(with_classes(member(1), &BOTH))
}

/// Ann and Bob (a member) and Zed (not a member) hold both classes in identity; Eve holds one.
pub(crate) async fn people(fx: &Fx) {
    for n in [1, 2, 6] {
        for class in BOTH {
            fx.hold(n, class).await;
        }
    }
    fx.hold(5, DataClass::Revenue).await;
}

/// A thread of Ann, who holds both classes, with Bob as collaborator.
pub(crate) async fn two_class_thread(fx: &Fx) -> String {
    people(fx).await;
    let t = fx
        .service
        .create(&ann(fx), input(json!({"goal": "numbers"})))
        .await
        .unwrap();
    fx.service
        .add_member(
            &ann(fx),
            &t.summary.key,
            AddMember {
                user_id: user(2),
                role: MemberRole::Collaborator,
            },
        )
        .await
        .unwrap();
    t.summary.key
}

/// Gives thread `number` a transcript with one blob and returns the blob's id.
async fn transcript(fx: &Fx, number: i64) -> Uuid {
    let sandbox_id = format!("th-{number}");
    sandbox::report_steps(
        &fx.deps,
        &sandbox_id,
        &StepReport {
            epoch: None,
            generation: 1,
            steps: vec![wrapt_threads_api::internal::StepItem {
                key: "start_agent".to_owned(),
                state: StepState::Done,
                started_at: Some(fx.now()),
                finished_at: Some(fx.now()),
                detail: None,
            }],
        },
    )
    .await
    .unwrap();
    sandbox::ingest(
        &fx.deps,
        &sandbox_id,
        &batch(
            1,
            vec![
                ev("message.agent", json!({"msg_id": "m1", "text": "hello"})),
                ev(
                    "tool.completed",
                    json!({"call_id": "c", "status": "ok", "output": "z".repeat(70 * 1024)}),
                ),
            ],
        ),
    )
    .await
    .unwrap();
    let page = fx
        .service
        .events(
            &fx.cx(with_classes(member(1), &BOTH)),
            &format!("TH-{number}"),
            1,
            None,
        )
        .await
        .unwrap();
    let reference = page.events[1].data["output_ref"]
        .as_str()
        .unwrap()
        .to_owned();
    reference.trim_start_matches("blob:").parse().unwrap()
}

/// Whether `p` reads the thread on every service path: detail, list, events, blob, the stream's
/// authorizer, the console and the search document's principals.
async fn reads_everywhere(
    fx: &Fx,
    p: &Principal,
    key: &str,
    blob: Uuid,
) -> Vec<(&'static str, bool)> {
    let cx = fx.cx(p.clone());
    let ok = |r: Result<(), ThreadsError>| match r {
        Ok(()) => true,
        Err(ThreadsError::NotFound) => false,
        Err(e) => panic!("unexpected {e:?}"),
    };
    let console = wrapt_threads::console_access(fx.deps.clone());
    vec![
        ("detail", ok(fx.service.get(&cx, key).await.map(drop))),
        (
            "list",
            fx.service
                .list(&cx, ListThreads::default())
                .await
                .unwrap()
                .items
                .iter()
                .any(|t| t.key == key),
        ),
        (
            "events",
            ok(fx.service.events(&cx, key, 1, None).await.map(drop)),
        ),
        ("blob", ok(fx.service.blob(&cx, key, blob).await.map(drop))),
        (
            "stream",
            wrapt_threads::stream::authorize(&fx.deps, p, key)
                .await
                .unwrap(),
        ),
        (
            "console",
            console.access(&cx, key, p.user_id).await.unwrap().is_some(),
        ),
    ]
}

fn assert_all(seen: &[(&'static str, bool)], expected: bool, who: &str) {
    for (path, reads) in seen {
        assert_eq!(*reads, expected, "{who} on {path}");
    }
}

#[tokio::test]
async fn an_owner_with_no_class_makes_an_org_visible_thread() {
    let fx = Fx::new().await;
    let t = fx.start("plain").await;
    assert!(
        fx.service
            .get(&fx.cx(member(2)), &t.summary.key)
            .await
            .is_ok()
    );
    let (vis, classes, class): (String, Vec<String>, Option<String>) = sqlx::query_as(
        "SELECT visibility, classes, data_class FROM threads.thread WHERE number = 1",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        (vis.as_str(), classes.is_empty(), class),
        ("org", true, None)
    );
}

#[tokio::test]
async fn an_owner_with_revenue_makes_a_thread_only_revenue_holders_see() {
    let fx = Fx::new().await;
    let ann = fx.cx(with_classes(member(1), &[DataClass::Revenue]));
    let t = fx
        .service
        .create(&ann, input(json!({"goal": "numbers"})))
        .await
        .unwrap();
    let key = t.summary.key.clone();
    assert_eq!(t.classes, [DataClass::Revenue]);
    let (classes, class): (Vec<String>, Option<String>) =
        sqlx::query_as("SELECT classes, data_class FROM threads.thread WHERE number = 1")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(classes, ["revenue"]);
    assert_eq!(class.as_deref(), Some("revenue"));
    for who in [member(2), admin(4), guest(3)] {
        assert_eq!(
            fx.service.get(&fx.cx(who), &key).await.unwrap_err(),
            ThreadsError::NotFound
        );
    }
    for who in [
        with_classes(member(5), &[DataClass::Revenue]),
        with_classes(admin(4), &[DataClass::Revenue]),
    ] {
        assert!(fx.service.get(&fx.cx(who), &key).await.is_ok());
    }
}

#[tokio::test]
async fn two_classes_make_the_thread_members_only_for_those_who_hold_both() {
    let fx = Fx::new().await;
    let key = two_class_thread(&fx).await;
    let blob = transcript(&fx, 1).await;
    let both = |n| with_classes(member(n), &BOTH);
    // Ann and Bob, who hold both, read it everywhere.
    assert_all(
        &reads_everywhere(&fx, &both(1), &key, blob).await,
        true,
        "ann",
    );
    assert_all(
        &reads_everywhere(&fx, &both(2), &key, blob).await,
        true,
        "bob",
    );
    // A person with one class, a non-member with both, an administrator without either: 404.
    for (who, p) in [
        ("eve", with_classes(member(5), &[DataClass::Revenue])),
        ("zed", both(6)),
        ("admin", admin(4)),
        ("admin with both", with_classes(admin(4), &BOTH)),
    ] {
        assert_all(&reads_everywhere(&fx, &p, &key, blob).await, false, who);
    }
    // The stored projection: restricted, the members who hold every class, the primary class.
    let (vis, principals, class): (String, Vec<Uuid>, Option<String>) = sqlx::query_as(
        "SELECT visibility, acl_principals, data_class FROM threads.thread WHERE number = 1",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    let mut expected = vec![user(1).as_uuid(), user(2).as_uuid()];
    expected.sort_unstable();
    assert_eq!(
        (vis.as_str(), class.as_deref()),
        ("restricted", Some("revenue"))
    );
    assert_eq!(principals, expected);
    let (gvis, gprincipals): (String, Vec<Uuid>) = sqlx::query_as(
        "SELECT visibility, acl_principals FROM graph.entity WHERE prefix = 'TH' AND number = 1",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        (gvis.as_str(), gprincipals),
        ("restricted", expected.clone())
    );
    // The search document carries every class and the same principals.
    let doc = wrapt_threads::search_provider(fx.deps.db.clone())
        .documents(&fx.system_cx(), {
            sqlx::query_scalar("SELECT id FROM threads.thread WHERE number = 1")
                .fetch_one(fx.test.admin())
                .await
                .unwrap()
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(doc.docs[0].acl.data_classes, BOTH);
    assert_eq!(doc.docs[0].acl.principals, expected);
}

#[tokio::test]
async fn adding_a_member_who_holds_only_one_class_is_refused() {
    let fx = Fx::new().await;
    let key = two_class_thread(&fx).await;
    let e = fx
        .service
        .add_member(
            &ann(&fx),
            &key,
            AddMember {
                user_id: user(5),
                role: MemberRole::Viewer,
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(e, ThreadsError::Invalid(_)), "{e:?}");
    let members: i64 = sqlx::query_scalar("SELECT count(*) FROM threads.thread_member")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(members, 2, "the refused person was not added");
}

#[tokio::test]
async fn a_member_who_loses_a_class_loses_the_thread_at_once_active_or_finished() {
    let fx = Fx::new().await;
    let active = two_class_thread(&fx).await;
    let blob = transcript(&fx, 1).await;
    // A second, finished thread of the same people.
    let second = fx
        .service
        .create(&ann(&fx), input(json!({"goal": "done work"})))
        .await
        .unwrap()
        .summary
        .key;
    fx.service
        .add_member(
            &ann(&fx),
            &second,
            AddMember {
                user_id: user(2),
                role: MemberRole::Collaborator,
            },
        )
        .await
        .unwrap();
    let blob2 = transcript(&fx, 2).await;
    fx.service
        .finish(&ann(&fx), &second, FinishThread::default(), None)
        .await
        .unwrap();
    let bob_both = with_classes(member(2), &BOTH);
    assert_all(
        &reads_everywhere(&fx, &bob_both, &active, blob).await,
        true,
        "bob before",
    );
    assert_all(
        &reads_everywhere(&fx, &bob_both, &second, blob2).await,
        true,
        "bob before",
    );
    // Identity drops crm.pii: Bob's next request carries one class only.
    fx.lose(2, DataClass::CrmPii).await;
    let bob_one = with_classes(member(2), &[DataClass::Revenue]);
    assert_all(
        &reads_everywhere(&fx, &bob_one, &active, blob).await,
        false,
        "bob active",
    );
    assert_all(
        &reads_everywhere(&fx, &bob_one, &second, blob2).await,
        false,
        "bob finished",
    );
    // The stored principals follow after one consumer run, for both threads.
    super::acl_sync::grant_revoked(&fx, 2, DataClass::CrmPii).await;
    for n in [1_i64, 2] {
        let principals: Vec<Uuid> =
            sqlx::query_scalar("SELECT acl_principals FROM threads.thread WHERE number = $1")
                .bind(n)
                .fetch_one(fx.test.admin())
                .await
                .unwrap();
        assert_eq!(principals, [user(1).as_uuid()], "TH-{n}");
    }
}

#[tokio::test]
async fn the_owner_gaining_a_class_raises_the_classification_before_the_grant_carries_it() {
    let fx = Fx::new().await;
    fx.hold(1, DataClass::Revenue).await;
    let ann_one = fx.cx(with_classes(member(1), &[DataClass::Revenue]));
    let t = fx
        .service
        .create(&ann_one, input(json!({"goal": "numbers"})))
        .await
        .unwrap();
    assert_eq!(t.classes, [DataClass::Revenue]);
    fx.hold(1, DataClass::CrmPii).await;
    wrapt_threads::grants::renew(&fx.deps).await.unwrap();
    let classes: Vec<String> =
        sqlx::query_scalar("SELECT classes FROM threads.thread WHERE number = 1")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(classes, ["revenue", "crm.pii"]);
    let grant = fx
        .deps
        .identity
        .agent_grants()
        .latest_for_sandbox(&fx.system_cx(), "th-1")
        .await
        .unwrap();
    let carried: Vec<String> = grant.data_classes.iter().map(ToString::to_string).collect();
    assert!(carried.contains(&"crm.pii".to_owned()), "{carried:?}");
    for c in &carried {
        assert!(
            classes.contains(c),
            "the grant carries {c}, the thread does not"
        );
    }
}

#[tokio::test]
async fn classes_never_drop_after_the_owner_loses_one() {
    let fx = Fx::new().await;
    people(&fx).await;
    let key = fx
        .service
        .create(&ann(&fx), input(json!({"goal": "numbers"})))
        .await
        .unwrap()
        .summary
        .key;
    fx.lose(1, DataClass::CrmPii).await;
    wrapt_threads::grants::renew(&fx.deps).await.unwrap();
    let ann_one = fx.cx(with_classes(member(1), &[DataClass::Revenue]));
    assert_eq!(
        fx.service.get(&ann_one, &key).await.unwrap_err(),
        ThreadsError::NotFound,
        "ann herself now lacks one"
    );
    let classes: Vec<String> =
        sqlx::query_scalar("SELECT classes FROM threads.thread WHERE number = 1")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(classes, ["revenue", "crm.pii"]);
}

#[tokio::test]
async fn a_narrowed_token_reads_nothing_of_a_thread_whose_class_it_lacks() {
    // Review finding 1: Ann holds both classes, but a token scoped `threads:read` and
    // `dc:revenue` may see revenue only. Every read path says 404; with both `dc:` scopes it reads.
    let api = Api::new().await;
    let fx = &api.fx;
    let key = two_class_thread(fx).await;
    let blob = transcript(fx, 1).await;
    for (token, reads) in [("tok-ann-narrow", false), ("tok-ann-wide", true)] {
        let want = if reads { 200 } else { 404 };
        let detail = api.get(token, &key).await;
        assert_eq!(detail.status, want, "detail as {token}: {}", detail.body);
        let list = api.list(token, "").await;
        assert_eq!(list.status, 200);
        assert_eq!(
            list.body["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["key"] == key.as_str()),
            reads,
            "list as {token}"
        );
        let events = api
            .call(
                token,
                "GET",
                "/api/v1/threads/{key}/events",
                &format!("/api/v1/threads/{key}/events"),
                &[],
                None,
            )
            .await;
        assert_eq!(events.status, want, "events as {token}");
        let blobs = api
            .call(
                token,
                "GET",
                "/api/v1/threads/{key}/blobs/{id}",
                &format!("/api/v1/threads/{key}/blobs/{blob}"),
                &[],
                None,
            )
            .await;
        assert_eq!(blobs.status, want, "blob as {token}");
    }
    // The same principals on the service paths the HTTP wrapt does not reach.
    let narrow = narrow_pat(&[DataClass::Revenue]);
    let wide = narrow_pat(&BOTH);
    assert_all(
        &reads_everywhere(fx, &narrow, &key, blob).await,
        false,
        "narrow token",
    );
    assert_all(
        &reads_everywhere(fx, &wide, &key, blob).await,
        true,
        "wide token",
    );
    // MCP `threads.get` for a person's token.
    let tools = wrapt_threads::mcp_tools(fx.deps.clone());
    let get = tools.iter().find(|t| t.name == "threads.get").unwrap();
    for (p, reads) in [(narrow, false), (wide, true)] {
        let out = (get.handler)(wrapt_mcp_api::ToolCall {
            cx: fx.cx(p),
            args: json!({"key": key}),
        })
        .await;
        assert_eq!(out.is_ok(), reads, "threads.get: {:?}", out.err());
    }
}

#[tokio::test]
async fn a_member_removed_from_a_class_granting_group_loses_the_thread_on_the_sweep() {
    // No event fires for a group-sync change (review finding 2): their requests fail at once
    // through the per-request check, and the sweep brings the stored principals along.
    let fx = Fx::new().await;
    fx.hold(1, DataClass::Revenue).await;
    fx.hold(1, DataClass::CrmPii).await;
    fx.hold(2, DataClass::Revenue).await;
    let group = fx.group_with(2, DataClass::CrmPii).await;
    let key = fx
        .service
        .create(&ann(&fx), input(json!({"goal": "numbers"})))
        .await
        .unwrap()
        .summary
        .key;
    fx.service
        .add_member(
            &ann(&fx),
            &key,
            AddMember {
                user_id: user(2),
                role: MemberRole::Collaborator,
            },
        )
        .await
        .unwrap();
    let principals = |fx: &Fx| {
        let pool = fx.test.admin().clone();
        async move {
            sqlx::query_scalar::<_, Vec<Uuid>>(
                "SELECT acl_principals FROM threads.thread WHERE number = 1",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    assert!(principals(&fx).await.contains(&user(2).as_uuid()));
    sqlx::query("DELETE FROM identity.group_member WHERE group_id = $1")
        .bind(group)
        .execute(fx.test.admin())
        .await
        .unwrap();
    let bob_one = with_classes(member(2), &[DataClass::Revenue]);
    assert_eq!(
        fx.service.get(&fx.cx(bob_one), &key).await.unwrap_err(),
        ThreadsError::NotFound
    );
    assert!(
        principals(&fx).await.contains(&user(2).as_uuid()),
        "not before the sweep"
    );
    wrapt_threads::acl_sweep::sweep(&fx.deps).await.unwrap();
    assert_eq!(principals(&fx).await, [user(1).as_uuid()]);
}

#[tokio::test]
async fn a_restricted_context_ref_narrows_the_thread_to_its_principals() {
    let fx = Fx::new().await;
    fx.entity(
        "M",
        40,
        "Board call",
        "restricted",
        &[user(1), user(2)],
        None,
    )
    .await;
    let ann = fx.cx(member(1));
    let t = fx
        .service
        .create(
            &ann,
            input(json!({"goal": "summarize", "context": ["M-40"]})),
        )
        .await
        .unwrap();
    let key = t.summary.key.clone();
    // Only the meeting's participants read the thread; others get 404, administrators included.
    assert!(fx.service.get(&fx.cx(member(2)), &key).await.is_ok());
    for who in [fx.cx(member(5)), fx.cx(admin(4))] {
        assert_eq!(
            fx.service.get(&who, &key).await.unwrap_err(),
            ThreadsError::NotFound
        );
    }
    let (vis, principals): (String, Vec<uuid::Uuid>) =
        sqlx::query_as("SELECT visibility, acl_principals FROM threads.thread WHERE number = 1")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(vis, "restricted");
    assert_eq!(principals, vec![user(1).as_uuid(), user(2).as_uuid()]);
    // Removing the ref does not widen the thread.
    let refs = fx.service.context(&ann, &key).await.unwrap();
    fx.service
        .remove_context(&ann, &key, refs[0].id)
        .await
        .unwrap();
    assert_eq!(
        fx.service.get(&fx.cx(member(5)), &key).await.unwrap_err(),
        ThreadsError::NotFound
    );
    // A second restricted ref intersects.
    fx.entity(
        "M",
        42,
        "Other call",
        "restricted",
        &[user(1), user(5)],
        None,
    )
    .await;
    fx.service
        .add_context(
            &ann,
            &key,
            AddContext {
                reference: "M-42".into(),
                note: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        fx.service.get(&fx.cx(member(2)), &key).await.unwrap_err(),
        ThreadsError::NotFound
    );
    assert_eq!(
        fx.service.get(&fx.cx(member(5)), &key).await.unwrap_err(),
        ThreadsError::NotFound
    );
    assert!(fx.service.get(&ann, &key).await.is_ok());
}

#[tokio::test]
async fn only_refs_the_owner_can_read_may_be_attached() {
    let fx = Fx::new().await;
    fx.entity("M", 40, "Board call", "restricted", &[user(2)], None)
        .await;
    let t = fx.start("x").await;
    let e = fx
        .service
        .add_context(
            &fx.cx(member(1)),
            &t.summary.key,
            AddContext {
                reference: "M-40".into(),
                note: None,
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(e, ThreadsError::Invalid(_)), "{e:?}");
}

#[tokio::test]
async fn a_private_thread_is_visible_to_its_members_only() {
    let fx = Fx::new().await;
    let ann = fx.cx(member(1));
    let t = fx
        .service
        .create(&ann, input(json!({"goal": "secret", "private": true})))
        .await
        .unwrap();
    let key = t.summary.key.clone();
    assert!(t.private);
    for who in [fx.cx(member(2)), fx.cx(admin(4))] {
        assert_eq!(
            fx.service.get(&who, &key).await.unwrap_err(),
            ThreadsError::NotFound
        );
    }
    // Adding a viewer lets them in, removing them takes it away at once.
    fx.service
        .add_member(
            &ann,
            &key,
            AddMember {
                user_id: user(2),
                role: MemberRole::Viewer,
            },
        )
        .await
        .unwrap();
    assert!(fx.service.get(&fx.cx(member(2)), &key).await.is_ok());
    fx.service.remove_member(&ann, &key, user(2)).await.unwrap();
    assert_eq!(
        fx.service.get(&fx.cx(member(2)), &key).await.unwrap_err(),
        ThreadsError::NotFound
    );
    // Making it public again.
    let open = fx
        .service
        .update(
            &ann,
            &key,
            ThreadPatch {
                private: Some(false),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert!(!open.private);
    assert!(fx.service.get(&fx.cx(member(2)), &key).await.is_ok());
}

#[tokio::test]
async fn an_open_thread_reaches_a_guest_member_only() {
    let fx = Fx::new().await;
    let ann = fx.cx(member(1));
    let t = fx.start("x").await;
    assert_eq!(
        fx.service
            .get(&fx.cx(guest(3)), &t.summary.key)
            .await
            .unwrap_err(),
        ThreadsError::NotFound
    );
    fx.service
        .add_member(
            &ann,
            &t.summary.key,
            AddMember {
                user_id: user(3),
                role: MemberRole::Viewer,
            },
        )
        .await
        .unwrap();
    assert!(
        fx.service
            .get(&fx.cx(guest(3)), &t.summary.key)
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn an_acl_change_updates_the_graph_entity_and_emits_an_event() {
    let fx = Fx::new().await;
    let ann = fx.cx(member(1));
    let t = fx.start("x").await;
    let before = fx.events("threads.thread.updated").await.len();
    fx.service
        .update(
            &ann,
            &t.summary.key,
            ThreadPatch {
                private: Some(true),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    let (vis, principals): (String, Vec<uuid::Uuid>) = sqlx::query_as(
        "SELECT visibility, acl_principals FROM graph.entity WHERE prefix = 'TH' AND number = 1",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(vis, "restricted");
    assert_eq!(principals, vec![user(1).as_uuid()]);
    let updates = fx.events("threads.thread.updated").await;
    assert_eq!(updates.len(), before + 1);
    let last: serde_json::Value = updates.last().unwrap().get("acl");
    assert_eq!(last["visibility"], "restricted");
    let payload: serde_json::Value = updates.last().unwrap().get("payload");
    assert_eq!(payload["changes"]["private"]["to"], true);
}

/// The id of the thread's graph entity.
async fn entity_id(fx: &Fx, key: &str) -> Uuid {
    let number: i64 = key.trim_start_matches("TH-").parse().unwrap();
    sqlx::query_scalar("SELECT id FROM graph.entity WHERE prefix = 'TH' AND number = $1")
        .bind(number)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn graph_filter_visible_requires_every_class_of_a_thread() {
    // Multi-class entities: the graph entity carries the thread's whole class set, so the search
    // post-filter hides the thread from a token narrowed below one of its classes.
    let fx = Fx::new().await;
    let key = two_class_thread(&fx).await;
    let id = entity_id(&fx, &key).await;
    let mut tx = fx.tx().await;
    let narrow = fx
        .graph
        .filter_visible(&mut tx, &narrow_pat(&[DataClass::Revenue]), &[id])
        .await
        .unwrap();
    assert!(
        narrow.is_empty(),
        "a token with only dc:revenue must not see the two-class thread"
    );
    let wide = fx
        .graph
        .filter_visible(&mut tx, &narrow_pat(&BOTH), &[id])
        .await
        .unwrap();
    assert!(wide.contains(&id), "a token with both classes sees it");
}

#[tokio::test]
async fn graph_resolve_restricts_a_thread_chip_below_its_classes() {
    let fx = Fx::new().await;
    let key = two_class_thread(&fx).await;
    let reference: wrapt_core::refs::Ref = key.parse().unwrap();
    let mut tx = fx.tx().await;
    let narrow = fx
        .graph
        .resolve_one(&mut tx, &narrow_pat(&[DataClass::Revenue]), &reference)
        .await
        .unwrap();
    assert_eq!(
        narrow.state,
        wrapt_graph::ResolveState::Restricted,
        "narrowed token: {narrow:?}"
    );
    assert!(
        narrow.title.is_none() && narrow.id.is_none(),
        "a restricted chip carries no title: {narrow:?}"
    );
    let wide = fx
        .graph
        .resolve_one(&mut tx, &narrow_pat(&BOTH), &reference)
        .await
        .unwrap();
    assert_eq!(wide.state, wrapt_graph::ResolveState::Active);
    assert!(wide.title.is_some(), "the wide token reads the title");
}

#[tokio::test]
async fn thread_events_snapshot_lists_every_class() {
    let fx = Fx::new().await;
    let key = two_class_thread(&fx).await;
    fx.service
        .update(
            &ann(&fx),
            &key,
            ThreadPatch {
                title: Some("Quarterly numbers".to_owned()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    for kind in ["threads.thread.created", "threads.thread.updated"] {
        let rows: Vec<serde_json::Value> = sqlx::query_scalar(
            "SELECT acl FROM events.outbox WHERE type = $1 AND subject_ref = $2",
        )
        .bind(kind)
        .bind(&key)
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
        assert!(!rows.is_empty(), "no {kind} event for {key}");
        for acl in rows {
            assert_eq!(
                acl["data_classes"],
                json!(["revenue", "crm.pii"]),
                "{kind} snapshot: {acl}"
            );
        }
    }
}

// ---- sources that name a membership set --------------------------------------------------------

/// A set (a restricted space, a page share, a group) that holds fictional user `n`; a group here,
/// without a data class.
async fn set_of(fx: &Fx, n: u128) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO identity.\"group\" (id, slug, name, source)
         VALUES ($1, $2, 'Fictional set', 'local')",
    )
    .bind(id)
    .bind(format!("set-{id}"))
    .execute(fx.test.admin())
    .await
    .unwrap();
    join_set(fx, id, n).await;
    id
}

async fn join_set(fx: &Fx, set: Uuid, n: u128) {
    sqlx::query("INSERT INTO identity.group_member (group_id, user_id) VALUES ($1, $2)")
        .bind(set)
        .bind(user(n).as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx.deps.identity.evict_cached_all();
}

async fn page_for(fx: &Fx, number: i64, sets: &[Uuid]) {
    let sets: Vec<wrapt_core::id::UserId> = sets
        .iter()
        .map(|s| wrapt_core::id::UserId::from_uuid(*s))
        .collect();
    fx.entity("N", number, "Shared page", "restricted", &sets, None)
        .await;
}

async fn add(fx: &Fx, cx: &wrapt_core::Ctx, key: &str, n: u128) -> Result<(), ThreadsError> {
    let input = AddMember {
        user_id: user(n),
        role: MemberRole::Viewer,
    };
    fx.service.add_member(cx, key, input).await.map(drop)
}

async fn opens(fx: &Fx, p: Principal, key: &str) -> bool {
    fx.service.get(&fx.cx(p), key).await.is_ok()
}

/// The page of a restricted space, or a page shared with one person, names a set and no person.
/// A private thread about it is open to its owner, and only to members who reach the page.
#[tokio::test]
async fn a_private_thread_about_a_page_that_names_a_set_opens_for_who_reaches_the_page() {
    let fx = Fx::new().await;
    let set = set_of(&fx, 1).await;
    page_for(&fx, 41, &[set]).await;
    let ann = || member(1).with_groups([set]);
    let cx = fx.cx(ann());
    let thread = fx
        .service
        .create(
            &cx,
            input(json!({"goal": "read it", "private": true, "context": ["N-41"]})),
        )
        .await
        .unwrap();
    let key = thread.summary.key;
    assert!(opens(&fx, ann(), &key).await);
    assert!(!opens(&fx, member(2), &key).await);
    let refused = add(&fx, &cx, &key, 2).await.unwrap_err();
    assert!(matches!(refused, ThreadsError::Invalid(_)), "{refused:?}");
    // Someone else in the set may join, and reads it only as a member.
    join_set(&fx, set, 5).await;
    let eve = || member(5).with_groups([set]);
    assert!(!opens(&fx, eve(), &key).await);
    add(&fx, &cx, &key, 5).await.unwrap();
    assert!(opens(&fx, eve(), &key).await);
}

#[tokio::test]
async fn a_two_class_thread_about_a_page_that_names_a_set_opens_for_its_owner() {
    let fx = Fx::new().await;
    people(&fx).await;
    let set = set_of(&fx, 1).await;
    page_for(&fx, 42, &[set]).await;
    let owner = || with_classes(member(1).with_groups([set]), &BOTH);
    let cx = fx.cx(owner());
    let thread = fx
        .service
        .create(&cx, input(json!({"goal": "numbers", "context": ["N-42"]})))
        .await
        .unwrap();
    let key = thread.summary.key;
    assert!(opens(&fx, owner(), &key).await);
    // Bob holds both classes and does not reach the page.
    let refused = add(&fx, &cx, &key, 2).await.unwrap_err();
    assert!(matches!(refused, ThreadsError::Invalid(_)), "{refused:?}");
    assert!(!opens(&fx, with_classes(member(2), &BOTH), &key).await);
}

/// Two pages shared separately name two sets that have nothing in common, and the same person is
/// in both.
#[tokio::test]
async fn a_thread_about_two_pages_opens_for_who_reaches_both() {
    let fx = Fx::new().await;
    let (first, second) = (set_of(&fx, 1).await, set_of(&fx, 1).await);
    page_for(&fx, 43, &[user(2).as_uuid(), first]).await;
    page_for(&fx, 44, &[user(5).as_uuid(), second]).await;
    let ann = || member(1).with_groups([first, second]);
    let cx = fx.cx(ann());
    let at_once = input(json!({"goal": "compare", "context": ["N-43", "N-44"]}));
    let one = input(json!({"goal": "compare", "context": ["N-43"]}));
    let mut keys = Vec::new();
    for start in [at_once, one] {
        let thread = fx.service.create(&cx, start).await.unwrap();
        keys.push(thread.summary.key);
    }
    assert!(opens(&fx, member(2), &keys[1]).await);
    let context = AddContext {
        reference: "N-44".into(),
        note: None,
    };
    fx.service
        .add_context(&cx, &keys[1], context)
        .await
        .unwrap();
    for key in &keys {
        assert!(opens(&fx, ann(), key).await, "{key}");
        for other in [member(2), member(5)] {
            assert!(!opens(&fx, other, key).await, "{key}");
        }
    }
}

/// A member who does not reach a page the thread starts to use loses the thread, and one who had
/// it under the same sources keeps it when the page is taken away: the transcript is theirs.
#[tokio::test]
async fn a_new_source_closes_the_thread_for_members_who_do_not_reach_it() {
    let fx = Fx::new().await;
    let set = set_of(&fx, 1).await;
    page_for(&fx, 45, &[set]).await;
    let ann = || member(1).with_groups([set]);
    let cx = fx.cx(ann());
    let thread = fx
        .service
        .create(&cx, input(json!({"goal": "plan", "private": true})))
        .await
        .unwrap();
    let key = thread.summary.key;
    add(&fx, &cx, &key, 2).await.unwrap();
    assert!(opens(&fx, member(2), &key).await);
    let context = AddContext {
        reference: "N-45".into(),
        note: None,
    };
    fx.service.add_context(&cx, &key, context).await.unwrap();
    assert!(!opens(&fx, member(2), &key).await);
    assert!(opens(&fx, ann(), &key).await);

    sqlx::query("DELETE FROM identity.group_member WHERE group_id = $1")
        .bind(set)
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx.deps.identity.evict_cached_all();
    let cx = fx.cx(member(1));
    let patch = ThreadPatch {
        title: Some("Renamed".to_owned()),
        ..ThreadPatch::default()
    };
    fx.service.update(&cx, &key, patch, None).await.unwrap();
    assert!(opens(&fx, member(1), &key).await);
    assert!(!opens(&fx, member(2), &key).await);
}
