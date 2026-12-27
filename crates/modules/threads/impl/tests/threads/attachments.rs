//! Files on messages (threads-composer TC6, E7): `PostMessage.attachments` and the first-input
//! release name files of the thread, checked before they are stored; the `AttachmentPolicy`
//! Threads gives the files service; and the held first message of a new thread.

use super::support::*;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_authz::Visibility;
use wrapt_core::Ctx;
use wrapt_files_api::{
    AttachmentAction, AttachmentPolicy, FileStatus, Owner, PolicyDenial, Purpose, UploadFacts,
};
use wrapt_threads::{LateAttachments, attachment_policy, sandbox};
use wrapt_threads_api::internal::{DriverCommandBody, DriverCommandsQuery, SendAttachment};
use wrapt_threads_api::{
    AddMember, MemberRole, MessagePosted, PostMessage, ReleaseFirstInput, ThreadsError,
};

const MIB: u64 = 1024 * 1024;
const MESSAGE: &str = "Please read the attached notes.";

fn pointers(e: &ThreadsError) -> Vec<String> {
    match e {
        ThreadsError::Invalid(errors) => errors.iter().map(|f| f.pointer.clone()).collect(),
        other => panic!("expected Invalid, got {other:?}"),
    }
}

async fn create(fx: &Fx, body: Value) -> wrapt_threads_api::Thread {
    fx.service
        .create(&fx.cx(member(1)), input(body))
        .await
        .unwrap()
}

async fn post(fx: &Fx, key: &str, files: Vec<Uuid>) -> Result<MessagePosted, ThreadsError> {
    fx.service
        .post_message(
            &fx.cx(member(1)),
            key,
            PostMessage {
                text: MESSAGE.to_owned(),
                refs: Vec::new(),
                interrupt: false,
                plan: false,
                attachments: files,
            },
        )
        .await
}

async fn release(fx: &Fx, key: &str, files: Vec<Uuid>) -> Result<MessagePosted, ThreadsError> {
    fx.service
        .first_input(
            &fx.cx(member(1)),
            key,
            ReleaseFirstInput { attachments: files },
        )
        .await
}

/// The `send` commands of generation 1 of sandbox `th-<n>`: text and attachments.
async fn sends(fx: &Fx, sandbox_id: &str) -> Vec<(String, Vec<SendAttachment>)> {
    sandbox::driver_commands(
        &fx.deps,
        sandbox_id,
        &DriverCommandsQuery {
            generation: 1,
            after: 0,
            wait: None,
        },
    )
    .await
    .unwrap()
    .commands
    .into_iter()
    .filter_map(|c| match c.body {
        DriverCommandBody::Send {
            text, attachments, ..
        } => Some((text, attachments)),
        _ => None,
    })
    .collect()
}

/// The `message.user` payloads and system-note codes of thread `number`, in order.
async fn chat(fx: &Fx, number: i64) -> Vec<(String, Value)> {
    sqlx::query_as(
        "SELECT kind, payload FROM threads.event
         WHERE thread_id = (SELECT id FROM threads.thread WHERE number = $1)
           AND kind IN ('message.user', 'system') ORDER BY seq",
    )
    .bind(number)
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

fn users(rows: &[(String, Value)]) -> Vec<&Value> {
    rows.iter()
        .filter(|r| r.0 == "message.user")
        .map(|r| &r.1)
        .collect()
}

/// Records on thread `number`'s sandbox what its machine announced.
async fn machine_announces(fx: &Fx, number: i64, capabilities: &[&str]) {
    sqlx::query(
        "UPDATE threads.sandbox SET machine = $2
         WHERE thread_id = (SELECT id FROM threads.thread WHERE number = $1)",
    )
    .bind(number)
    .bind(json!({"capabilities": capabilities}))
    .execute(fx.test.admin())
    .await
    .unwrap();
}

async fn thread_with_message(fx: &Fx) -> String {
    create(fx, json!({"message": "Start here."}))
        .await
        .summary
        .key
}

/// The sentence of a `422` at `/attachments`.
fn sentence(e: &ThreadsError) -> &str {
    match e {
        ThreadsError::Invalid(errors) => &errors[0].message,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_file_of_another_thread_is_refused_at_attachments() {
    let fx = Fx::new().await;
    let one = thread_with_message(&fx).await;
    let two = thread_with_message(&fx).await;
    let foreign = fx.files.ready(&two, "notes.txt", b"notes");
    let e = post(&fx, &one, vec![foreign]).await.unwrap_err();
    assert_eq!(pointers(&e), ["/attachments"]);
    assert_eq!(sentence(&e), "That file is not available.");
    // An id nobody knows is refused the same way.
    let e = post(&fx, &one, vec![Uuid::now_v7()]).await.unwrap_err();
    assert_eq!(pointers(&e), ["/attachments"]);
    assert_eq!(sentence(&e), "That file is not available.");
    // So is an unfinished upload of another thread: the answer tells nothing about it (review).
    let unfinished = fx.files.seed(
        &two,
        "draft.txt",
        b"draft",
        FileStatus::Pending,
        Purpose::Attachment,
    );
    let e = post(&fx, &one, vec![unfinished]).await.unwrap_err();
    assert_eq!(sentence(&e), "That file is not available.");
    // Nothing was stored or queued.
    assert_eq!(users(&chat(&fx, 1).await).len(), 1);
}

#[tokio::test]
async fn a_file_that_is_not_complete_is_refused_at_attachments() {
    let fx = Fx::new().await;
    let key = thread_with_message(&fx).await;
    let pending = fx.files.seed(
        &key,
        "notes.txt",
        b"notes",
        FileStatus::Pending,
        Purpose::Attachment,
    );
    let e = post(&fx, &key, vec![pending]).await.unwrap_err();
    assert_eq!(pointers(&e), ["/attachments"]);
    // A file of another purpose is not an attachment either.
    let image = fx
        .files
        .seed(&key, "logo.png", b"png", FileStatus::Ready, Purpose::Image);
    let e = post(&fx, &key, vec![image]).await.unwrap_err();
    assert_eq!(pointers(&e), ["/attachments"]);
    assert_eq!(sentence(&e), "That file is not available.");
}

#[tokio::test]
async fn the_policy_refuses_an_oversized_file_and_the_eleventh_attachment_is_refused() {
    let fx = Fx::new().await;
    let key = thread_with_message(&fx).await;
    let policy = policy_of(&fx);
    let owner = owner_of(&fx, 1).await;
    let upload = |size: u64| {
        AttachmentAction::Upload(UploadFacts {
            purpose: Purpose::Attachment,
            size,
            content_type: "text/plain".to_owned(),
            filename: "notes.txt".to_owned(),
            verified: false,
        })
    };
    let cx = fx.cx(member(1));
    policy
        .authorize(&cx, &owner, upload(25 * MIB))
        .await
        .unwrap();
    assert_eq!(
        policy.authorize(&cx, &owner, upload(25 * MIB + 1)).await,
        Err(PolicyDenial::Invalid {
            pointer: "/size".to_owned(),
            message: "Files can be at most 25 MB.".to_owned(),
        })
    );
    // Another purpose is refused at `/purpose`.
    let image = AttachmentAction::Upload(UploadFacts {
        purpose: Purpose::Image,
        size: 10,
        content_type: "image/png".to_owned(),
        filename: "a.png".to_owned(),
        verified: false,
    });
    assert!(matches!(
        policy.authorize(&cx, &owner, image).await,
        Err(PolicyDenial::Invalid { pointer, .. }) if pointer == "/purpose"
    ));
    // The policy sees one upload at a time, so the message's cap is checked when posting.
    let ten: Vec<Uuid> = (0..10)
        .map(|i| fx.files.ready(&key, &format!("f{i}.txt"), b"x"))
        .collect();
    let eleven: Vec<Uuid> = ten
        .iter()
        .copied()
        .chain([fx.files.ready(&key, "f10.txt", b"x")])
        .collect();
    let e = post(&fx, &key, eleven).await.unwrap_err();
    assert_eq!(pointers(&e), ["/attachments"]);
    post(&fx, &key, ten).await.unwrap();
}

#[tokio::test]
async fn a_file_an_earlier_message_named_is_refused_and_a_duplicate_too() {
    let fx = Fx::new().await;
    let key = thread_with_message(&fx).await;
    let file = fx.files.ready(&key, "notes.txt", b"notes");
    let e = post(&fx, &key, vec![file, file]).await.unwrap_err();
    assert_eq!(pointers(&e), ["/attachments"]);
    post(&fx, &key, vec![file]).await.unwrap();
    let e = post(&fx, &key, vec![file]).await.unwrap_err();
    assert_eq!(pointers(&e), ["/attachments"]);
    let named: i64 = sqlx::query_scalar("SELECT count(*) FROM threads.message_attachment")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(named, 1);
}

#[tokio::test]
async fn a_follow_up_with_attachments_is_stored_and_queued_with_them() {
    let fx = Fx::new().await;
    let key = thread_with_message(&fx).await;
    let file = fx.files.ready(&key, "notes.txt", b"notes");
    post(&fx, &key, vec![file]).await.unwrap();
    let rows = chat(&fx, 1).await;
    let stored = users(&rows);
    assert_eq!(stored.len(), 2);
    assert_eq!(stored[1]["text"], MESSAGE);
    assert_eq!(
        stored[1]["attachments"],
        json!([{"name": "notes.txt", "file_id": file}])
    );
    let queued = sends(&fx, "th-1").await;
    let follow_up = queued.iter().find(|s| s.0 == MESSAGE).unwrap();
    assert_eq!(
        follow_up.1,
        [SendAttachment {
            name: "notes.txt".to_owned(),
            file_id: file
        }]
    );
    // A message without files stores none and queues none.
    post(&fx, &key, Vec::new()).await.unwrap();
    let rows = chat(&fx, 1).await;
    assert!(users(&rows)[2].get("attachments").is_none());
}

#[tokio::test]
async fn holding_the_first_input_then_releasing_it_delivers_it_once_with_the_files() {
    let fx = Fx::new().await;
    let t = create(&fx, json!({"message": MESSAGE, "hold_first_input": true})).await;
    let key = t.summary.key;
    // Held: no chat message, no command, the title still comes from the message.
    assert_eq!(t.summary.title, MESSAGE);
    assert!(chat(&fx, 1).await.is_empty());
    assert!(sends(&fx, "th-1").await.is_empty());
    let file = fx.files.ready(&key, "notes.txt", b"notes");
    let posted = release(&fx, &key, vec![file]).await.unwrap();
    assert!(!posted.queued);
    let rows = chat(&fx, 1).await;
    let stored = users(&rows);
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0]["text"], MESSAGE);
    assert_eq!(
        stored[0]["attachments"],
        json!([{"name": "notes.txt", "file_id": file}])
    );
    let queued = sends(&fx, "th-1").await;
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].0, MESSAGE);
    assert_eq!(queued[0].1.len(), 1);
    assert_eq!(queued[0].1[0].file_id, file);
    // The draft is gone, so a second release is a conflict and sends nothing more.
    let again = release(&fx, &key, Vec::new()).await.unwrap_err();
    assert!(matches!(again, ThreadsError::Conflict(_)), "{again:?}");
    assert_eq!(sends(&fx, "th-1").await.len(), 1);
    let posted_events = fx.events("threads.message.posted").await;
    assert_eq!(
        posted_events.len(),
        1,
        "only the release announces the message"
    );
}

#[tokio::test]
async fn a_release_after_the_session_started_is_sent_as_a_follow_up() {
    let fx = Fx::new().await;
    let key = create(&fx, json!({"message": MESSAGE, "hold_first_input": true}))
        .await
        .summary
        .key;
    // A turn ran while the draft was held (console input), so the session takes no first input.
    sqlx::query("UPDATE threads.thread SET session_started = true WHERE number = 1")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let file = fx.files.ready(&key, "notes.txt", b"notes");
    release(&fx, &key, vec![file]).await.unwrap();
    let queued = sends(&fx, "th-1").await;
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].0, MESSAGE);
    assert_eq!(queued[0].1.len(), 1);
    assert_eq!(queued[0].1[0].file_id, file);
}

/// The stored `send` payloads (the plan flag is omitted from the poll's answer when false).
async fn stored_sends(fx: &Fx) -> Vec<Value> {
    sqlx::query_scalar(
        "SELECT payload FROM threads.driver_command WHERE kind = 'send' ORDER BY seq",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn a_held_first_message_keeps_plan_first_when_it_is_released() {
    let fx = Fx::new().await;
    let key = create(
        &fx,
        json!({"message": MESSAGE, "hold_first_input": true, "plan_first": true}),
    )
    .await
    .summary
    .key;
    let file = fx.files.ready(&key, "notes.txt", b"notes");
    release(&fx, &key, vec![file]).await.unwrap();
    let rows = chat(&fx, 1).await;
    let stored = users(&rows);
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0]["plan"], true, "{}", stored[0]);
    let sends = stored_sends(&fx).await;
    assert_eq!(sends.len(), 1, "{sends:?}");
    assert_eq!(sends[0]["plan"], true, "{}", sends[0]);
}

#[tokio::test]
async fn a_plan_first_draft_released_after_the_session_started_is_a_plan_follow_up() {
    let fx = Fx::new().await;
    let key = create(
        &fx,
        json!({"message": MESSAGE, "hold_first_input": true, "plan_first": true}),
    )
    .await
    .summary
    .key;
    sqlx::query("UPDATE threads.thread SET session_started = true WHERE number = 1")
        .execute(fx.test.admin())
        .await
        .unwrap();
    release(&fx, &key, Vec::new()).await.unwrap();
    let sends = stored_sends(&fx).await;
    assert_eq!(sends.len(), 1, "{sends:?}");
    assert_eq!(sends[0]["plan"], true, "{}", sends[0]);
}

#[tokio::test]
async fn a_released_draft_keeps_only_entity_keys_as_refs() {
    let fx = Fx::new().await;
    let text = "Use df[[\"col\"]] as in [[T-205]].";
    let key = create(&fx, json!({"message": text, "hold_first_input": true}))
        .await
        .summary
        .key;
    release(&fx, &key, Vec::new()).await.unwrap();
    let rows = chat(&fx, 1).await;
    assert_eq!(users(&rows)[0]["refs"], json!(["T-205"]));
}

#[tokio::test]
async fn a_release_before_admission_is_sent_by_admission() {
    let fx = Fx::new().await;
    fx.leases.set_seat(false);
    let t = create(&fx, json!({"message": MESSAGE, "hold_first_input": true})).await;
    let key = t.summary.key;
    let file = fx.files.ready(&key, "notes.txt", b"notes");
    release(&fx, &key, vec![file]).await.unwrap();
    let commands: i64 = sqlx::query_scalar("SELECT count(*) FROM threads.driver_command")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(commands, 0, "nothing is sent before admission");
    fx.leases.set_seat(true);
    assert_eq!(
        wrapt_threads::pool::jobs::dispatch(&fx.deps).await.unwrap(),
        1
    );
    let queued = sends(&fx, "th-1").await;
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].1[0].file_id, file);
}

#[tokio::test]
async fn the_sweep_releases_a_held_draft_once_without_attachments() {
    let fx = Fx::new().await;
    create(&fx, json!({"message": MESSAGE, "hold_first_input": true})).await;
    // Younger than 15 minutes: untouched.
    fx.advance(14 * 60);
    assert_eq!(
        wrapt_threads::sweeps::first_input_release(&fx.deps)
            .await
            .unwrap(),
        0
    );
    assert!(chat(&fx, 1).await.is_empty());
    fx.advance(2 * 60);
    assert_eq!(
        wrapt_threads::sweeps::first_input_release(&fx.deps)
            .await
            .unwrap(),
        1
    );
    let rows = chat(&fx, 1).await;
    let stored = users(&rows);
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0]["text"], MESSAGE);
    assert!(stored[0].get("attachments").is_none());
    let notes: Vec<&Value> = rows
        .iter()
        .filter(|r| r.0 == "system")
        .map(|r| &r.1)
        .collect();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0]["code"], "first_input.files_missing");
    assert_eq!(
        notes[0]["text"],
        "The attached files did not arrive, so the first message was sent without them."
    );
    assert_eq!(sends(&fx, "th-1").await.len(), 1);
    // A second run finds nothing.
    assert_eq!(
        wrapt_threads::sweeps::first_input_release(&fx.deps)
            .await
            .unwrap(),
        0
    );
    assert_eq!(chat(&fx, 1).await.len(), 2);
    let draft: Option<String> =
        sqlx::query_scalar("SELECT first_input_draft FROM threads.thread WHERE number = 1")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(draft, None);
}

#[tokio::test]
async fn holding_needs_a_message_and_a_held_thread_takes_no_other_message() {
    let fx = Fx::new().await;
    let e = fx
        .service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "no message", "hold_first_input": true})),
        )
        .await
        .unwrap_err();
    assert_eq!(pointers(&e), ["/hold_first_input"]);
    let key = create(&fx, json!({"message": MESSAGE, "hold_first_input": true}))
        .await
        .summary
        .key;
    let e = post(&fx, &key, Vec::new()).await.unwrap_err();
    assert!(
        matches!(&e, ThreadsError::Conflict(m) if m == "The first message is still being prepared."),
        "{e:?}"
    );
    // A thread that holds nothing refuses a release.
    let plain = thread_with_message(&fx).await;
    let e = release(&fx, &plain, Vec::new()).await.unwrap_err();
    assert!(
        matches!(&e, ThreadsError::Conflict(m) if m == "The first message was already sent."),
        "{e:?}"
    );
    // Only people who talk may release.
    let e = fx
        .service
        .first_input(&fx.cx(member(2)), &key, ReleaseFirstInput::default())
        .await
        .unwrap_err();
    assert!(matches!(
        e,
        ThreadsError::NotFound | ThreadsError::Forbidden
    ));
    release(&fx, &key, Vec::new()).await.unwrap();
    let e = release(&fx, &key, Vec::new()).await.unwrap_err();
    assert!(matches!(e, ThreadsError::Conflict(_)));
}

#[tokio::test]
async fn files_need_a_machine_that_announced_attachments_v1() {
    let fx = Fx::new().await;
    let key = thread_with_message(&fx).await;
    let file = fx.files.ready(&key, "notes.txt", b"notes");
    // A machine of an older image reported.
    machine_announces(&fx, 1, &["skills_v1", "harness_v1"]).await;
    let e = post(&fx, &key, vec![file]).await.unwrap_err();
    assert_eq!(pointers(&e), ["/attachments"]);
    match &e {
        ThreadsError::Invalid(errors) => assert_eq!(
            errors[0].message,
            "Restart the thread on a newer machine image to use this."
        ),
        other => panic!("{other:?}"),
    }
    // A message without files is still fine on that machine.
    post(&fx, &key, Vec::new()).await.unwrap();
    // The machine of a newer image takes them.
    machine_announces(&fx, 1, &["skills_v1", "attachments_v1"]).await;
    post(&fx, &key, vec![file]).await.unwrap();
}

#[tokio::test]
async fn a_machine_reported_before_its_guest_announced_is_not_refused() {
    let fx = Fx::new().await;
    let key = thread_with_message(&fx).await;
    let held = create(&fx, json!({"message": MESSAGE, "hold_first_input": true}))
        .await
        .summary
        .key;
    // The control plane reports a claimed or booting machine without a capability list (review).
    for number in [1, 2] {
        sqlx::query(
            "UPDATE threads.sandbox SET machine = $2
             WHERE thread_id = (SELECT id FROM threads.thread WHERE number = $1)",
        )
        .bind(number)
        .bind(json!({"id": "m-fictional-1"}))
        .execute(fx.test.admin())
        .await
        .unwrap();
    }
    let view = fx.service.get(&fx.cx(member(1)), &key).await.unwrap();
    assert_eq!(view.sandbox.unwrap().capabilities, None);
    let file = fx.files.ready(&key, "notes.txt", b"notes");
    post(&fx, &key, vec![file]).await.unwrap();
    let file = fx.files.ready(&held, "brief.txt", b"brief");
    release(&fx, &held, vec![file]).await.unwrap();
}

#[tokio::test]
async fn holding_is_refused_up_front_where_the_runner_lacks_attachments_v1() {
    let fx = Fx::new().await;
    let first = thread_with_message(&fx).await;
    // A guest of the `default` runner reported without the capability.
    machine_announces(&fx, 1, &["skills_v1"]).await;
    let _ = first;
    let e = fx
        .service
        .create(
            &fx.cx(member(1)),
            input(json!({"message": MESSAGE, "hold_first_input": true})),
        )
        .await
        .unwrap_err();
    assert_eq!(pointers(&e), ["/hold_first_input"]);
    // Without holding the same create is fine.
    create(&fx, json!({"message": MESSAGE})).await;
}

#[tokio::test]
async fn the_machine_capabilities_show_on_the_thread() {
    let fx = Fx::new().await;
    let key = thread_with_message(&fx).await;
    let view = fx.service.get(&fx.cx(member(1)), &key).await.unwrap();
    assert_eq!(view.sandbox.unwrap().capabilities, None);
    machine_announces(&fx, 1, &["attachments_v1"]).await;
    let view = fx.service.get(&fx.cx(member(1)), &key).await.unwrap();
    assert_eq!(
        view.sandbox.unwrap().capabilities,
        Some(vec!["attachments_v1".to_owned()])
    );
}

fn policy_of(fx: &Fx) -> std::sync::Arc<dyn AttachmentPolicy> {
    let late = LateAttachments::new();
    assert!(late.set(&fx.deps));
    attachment_policy(late)
}

async fn owner_of(fx: &Fx, number: i64) -> Owner {
    let id: Uuid = sqlx::query_scalar("SELECT id FROM threads.thread WHERE number = $1")
        .bind(number)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    Owner {
        id,
        reference: format!("TH-{number}").parse().unwrap(),
        module: "threads".to_owned(),
        visibility: Visibility::Org,
        acl_principals: Vec::new(),
        data_class: None,
    }
}

fn upload() -> AttachmentAction {
    AttachmentAction::Upload(UploadFacts {
        purpose: Purpose::Attachment,
        size: 10,
        content_type: "text/plain".to_owned(),
        filename: "notes.txt".to_owned(),
        verified: false,
    })
}

fn agent_cx(fx: &Fx) -> Ctx {
    let (actor, principal) = agent(1);
    Ctx::builder(actor, principal, fx.clock.clone())
        .build()
        .unwrap()
}

#[tokio::test]
async fn the_policy_lets_the_owner_and_collaborators_upload_and_refuses_agents_and_viewers() {
    let fx = Fx::new().await;
    let key = thread_with_message(&fx).await;
    for (who, role) in [(2, MemberRole::Collaborator), (4, MemberRole::Viewer)] {
        fx.service
            .add_member(
                &fx.cx(member(1)),
                &key,
                AddMember {
                    user_id: user(who),
                    role,
                },
            )
            .await
            .unwrap();
    }
    let policy = policy_of(&fx);
    let owner = owner_of(&fx, 1).await;
    // The owner and a collaborator may upload; a viewer may not; nor may an agent, even the
    // thread's own, nor somebody who is no member.
    policy
        .authorize(&fx.cx(member(1)), &owner, upload())
        .await
        .unwrap();
    policy
        .authorize(&fx.cx(member(2)), &owner, upload())
        .await
        .unwrap();
    for denied in [fx.cx(member(4)), fx.cx(member(5)), agent_cx(&fx)] {
        assert_eq!(
            policy.authorize(&denied, &owner, upload()).await,
            Err(PolicyDenial::Forbidden)
        );
    }
    // Reading is the base check's business: a viewer passes the policy.
    policy
        .authorize(&fx.cx(member(4)), &owner, AttachmentAction::Read)
        .await
        .unwrap();
    // A finished thread takes no more files.
    fx.service
        .finish(
            &fx.cx(member(1)),
            &key,
            wrapt_threads_api::FinishThread::default(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        policy.authorize(&fx.cx(member(1)), &owner, upload()).await,
        Err(PolicyDenial::Forbidden)
    );
    // Another module's owner is not ours.
    let mut other = owner_of(&fx, 1).await;
    other.module = "tasks".to_owned();
    assert_eq!(
        policy.authorize(&fx.cx(member(1)), &other, upload()).await,
        Err(PolicyDenial::NotFound)
    );
}

/// Reports sandbox `sandbox_id` ready on a machine that announces `capabilities`.
async fn ready(fx: &Fx, sandbox_id: &str, capabilities: &[&str]) {
    use wrapt_threads_api::SandboxState;
    use wrapt_threads_api::internal::{MachineInfo, StateReport, Transition};
    let r = StateReport {
        epoch: None,
        runner_user: None,
        generation: 1,
        transition: Transition::Attach,
        attempt: 1,
        state: SandboxState::Ready,
        machine: Some(MachineInfo {
            id: "m-fictional-1".to_owned(),
            address: Some("10.20.0.7".parse().unwrap()),
            image: Some("registry.example/wrapt-thread:stable".to_owned()),
            limits: None,
            zone: None,
            started_at: None,
            wrapt: None,
            capabilities: capabilities.iter().map(|c| (*c).to_owned()).collect(),
        }),
        workspace_ref: None,
        snapshot_ref: None,
        dirty: None,
        error: None,
        unsupported: None,
    };
    sandbox::report_state(&fx.deps, sandbox_id, &r)
        .await
        .unwrap();
}

async fn status(fx: &Fx, number: i64) -> (String, Option<String>, Option<String>) {
    sqlx::query_as(
        "SELECT status, failure_class, failure_detail FROM threads.thread WHERE number = $1",
    )
    .bind(number)
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

const ATTACHMENTS_GAP: &str = "this machine image cannot receive attached files; rebuild the thread image (it needs the attachments_v1 capability)";

#[tokio::test]
async fn a_first_input_with_files_on_a_machine_without_the_capability_fails_start_agent() {
    let fx = Fx::new().await;
    // Nothing has reported on the runner yet, so holding is allowed; the machines that boot are old.
    for (n, files) in [(1, true), (2, false)] {
        let t = create(&fx, json!({"message": MESSAGE, "hold_first_input": true})).await;
        let ids = if files {
            vec![fx.files.ready(&t.summary.key, "notes.txt", b"notes")]
        } else {
            Vec::new()
        };
        release(&fx, &t.summary.key, ids).await.unwrap();
        assert_eq!(t.summary.key, format!("TH-{n}"));
    }
    for n in [1, 2] {
        ready(&fx, &format!("th-{n}"), &["skills_v1", "harness_v1"]).await;
    }
    let (state, class, detail) = status(&fx, 1).await;
    assert_eq!(state, "failed");
    assert_eq!(class.as_deref(), Some("driver_failed"));
    assert_eq!(detail.as_deref(), Some(ATTACHMENTS_GAP));
    let step: (String, Option<String>) = sqlx::query_as(
        "SELECT state, detail FROM threads.provision_step
         WHERE key = 'start_agent' AND thread_id = (SELECT id FROM threads.thread WHERE number = 1)",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        step,
        ("failed".to_owned(), Some(ATTACHMENTS_GAP.to_owned()))
    );
    // The same machine is fine for a first input without files.
    assert_ne!(status(&fx, 2).await.0, "failed");
}

#[tokio::test]
async fn a_first_input_with_files_on_a_machine_with_the_capability_proceeds() {
    let fx = Fx::new().await;
    let t = create(&fx, json!({"message": MESSAGE, "hold_first_input": true})).await;
    let file = fx.files.ready(&t.summary.key, "notes.txt", b"notes");
    release(&fx, &t.summary.key, vec![file]).await.unwrap();
    ready(&fx, "th-1", &["attachments_v1"]).await;
    assert_ne!(status(&fx, 1).await.0, "failed");
}
