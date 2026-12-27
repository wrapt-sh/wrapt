//! Meetings' C8 handlers (CC3 G7, plan D15): the six obligations of ADR-0090 that a handler
//! owns, the draft's insert and revert, and review B2: an agent's `set_recording` proposal is
//! never applied without a person's recorded approval.

use std::sync::Arc;

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::actor::{Actor, AgentInfo, AgentKind};
use wrapt_core::id::GrantId;
use wrapt_core::principal::Role;
use wrapt_core::{Ctx, ErrorCode};
use wrapt_meetings::{LateMeetings, apply_handlers};
use wrapt_shell_api::{
    ApplyCall, ApplyError, ApplyHandler, Attempt, Operation, PolicyFloor, ProposalClass,
    ProposalId, ProposalState, ProposalView, RevertCall, Settled, Target,
};

use super::support::ai::growth_insights;
use super::support::notes::NoteSpec;
use super::support::{Fx, user};

const ADA: u128 = 1;
const BEN: u128 = 2;

fn handler(f: &Fx, kind: &str) -> Arc<dyn ApplyHandler> {
    let late = LateMeetings::new();
    late.set(f.deps.clone());
    apply_handlers(late)
        .into_iter()
        .find(|h| h.kind() == kind)
        .unwrap()
}

async fn growth() -> (Fx, Uuid) {
    let f = Fx::new().await;
    let id = f
        .process(&NoteSpec::growth("not_aaa", "evt-1"), growth_insights())
        .await;
    (f, id)
}

fn agent_actor(n: u128) -> Actor {
    Actor::Agent {
        user_id: user(n),
        agent: AgentInfo {
            kind: AgentKind::Thread,
            reference: "TH-1".parse().unwrap(),
            grant_id: GrantId::new(),
            provider: "claude_code".into(),
        },
    }
}

fn view(meeting: Uuid, proposer: Actor, payload: Value) -> ProposalView {
    ProposalView {
        id: ProposalId::new(),
        key: "PC-1".parse().unwrap(),
        kind: String::new(),
        class: ProposalClass::EntityPatch,
        state: ProposalState::Pending,
        target: Some(Target {
            reference: "M-1".parse().unwrap(),
            id: meeting,
        }),
        base_version: None,
        payload,
        edits: None,
        validated: None,
        applied: None,
        created_by: proposer.user_id(),
        proposer,
    }
}

/// Ada, who holds the class that private meetings need to be read.
fn owner(f: &Fx) -> Ctx {
    f.session_with(
        ADA,
        Role::Member,
        &[wrapt_core::principal::DataClass::RecordingsPrivate],
    )
}

fn approved(mut v: ProposalView) -> ProposalView {
    v.state = ProposalState::Approved;
    v.validated = Some(json!({"recording": "import"}));
    v
}

async fn apply(
    h: &dyn ApplyHandler,
    cx: &Ctx,
    v: &ProposalView,
    n: u64,
) -> Result<wrapt_shell_api::Applied, ApplyError> {
    h.apply(
        cx,
        &ApplyCall {
            view: v,
            edits: v.edits.as_ref(),
            attempt: Attempt(n),
        },
    )
    .await
}

#[tokio::test]
async fn apply_handler_refuses_unapproved_agent_proposal() {
    let (f, meeting) = growth().await;
    let h = handler(&f, "meetings.set_recording");
    let ada = f.session(ADA, Role::Member);
    let v = view(
        meeting,
        agent_actor(ADA),
        json!({"action": "skip", "changes": []}),
    );

    // Submission: the agent's own validate passes and floors the proposal at review.
    let agent = f.agent(ADA, &["meetings:write", "meetings:read"], &[]);
    let validated = h.validate(&agent, &v, None).await.unwrap();
    assert_eq!(validated.policy_floor, Some(PolicyFloor::Review));
    assert_eq!(validated.fields, ["recording"]);
    assert_eq!(validated.current["recording"], "import");

    // No recorded approval: apply refuses, whoever asks and whatever its policy would have said.
    for cx in [&ada, &agent, &f.cx()] {
        let error = apply(&*h, cx, &v, 1).await.unwrap_err();
        assert!(
            matches!(&error, ApplyError::Refused { code, .. } if *code == ErrorCode::Forbidden),
            "{error:?}"
        );
    }
    // An agent asking for an approved proposal that no person approved is refused in validate too.
    let mut late = v.clone();
    late.state = ProposalState::Approved;
    assert!(matches!(
        h.validate(&agent, &late, None).await,
        Err(ApplyError::Refused {
            code: ErrorCode::Forbidden,
            ..
        })
    ));
    let state: String =
        sqlx::query_scalar("SELECT record_decision FROM meetings.meeting WHERE id = $1")
            .bind(meeting)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(state, "import", "nothing changed");
    assert_eq!(
        f.count("apply_ledger").await,
        0,
        "nor was a ledger row written"
    );

    // With the person's approval recorded it applies, as the person.
    let ok = approved(v.clone());
    let applied = apply(&*h, &ada, &ok, 1).await.unwrap();
    assert_eq!(applied.inverse["recording"], "import");
    assert_eq!(applied.inverse["after"], "skip");
    let state: String =
        sqlx::query_scalar("SELECT record_decision FROM meetings.meeting WHERE id = $1")
            .bind(meeting)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(state, "skip");
}

#[tokio::test]
async fn a_person_validates_and_applies_under_their_own_permissions() {
    let (f, meeting) = growth().await;
    let h = handler(&f, "meetings.set_recording");
    let payload = json!({"action": "private", "changes": []});
    // Ada's own request carries no floor.
    let own = view(meeting, Actor::User { user_id: user(ADA) }, payload.clone());
    let ada = f.session(ADA, Role::Member);
    assert_eq!(
        h.validate(&ada, &own, None).await.unwrap().policy_floor,
        None
    );

    // Ben, a participant, may not make it private: refused at approval, and nothing is written.
    let ben = f.session(BEN, Role::Member);
    let from_agent = view(meeting, agent_actor(BEN), payload);
    assert!(matches!(
        h.validate(&ben, &from_agent, None).await,
        Err(ApplyError::Refused {
            code: ErrorCode::Forbidden,
            ..
        })
    ));
    assert!(matches!(
        apply(&*h, &ben, &approved(from_agent), 1).await,
        Err(ApplyError::Refused {
            code: ErrorCode::Forbidden,
            ..
        })
    ));

    // A reviewer's edit changes the action: private becomes skip.
    let v = approved(view(
        meeting,
        agent_actor(ADA),
        json!({"action": "private", "changes": []}),
    ));
    let edits = json!({"recording": "skip"});
    let applied = h
        .apply(
            &ada,
            &ApplyCall {
                view: &v,
                edits: Some(&edits),
                attempt: Attempt(1),
            },
        )
        .await
        .unwrap();
    assert_eq!(applied.inverse["after"], "skip");
    assert_eq!(applied.inverse["purged"], true);
    // A skip that purged content cannot be reverted.
    let error = h
        .revert(
            &ada,
            &RevertCall {
                view: &v,
                applied: &applied,
                attempt: Attempt(1),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(error, ApplyError::Unsupported);
}

#[tokio::test]
async fn private_change_reverts_and_a_moved_target_conflicts() {
    let (f, meeting) = growth().await;
    let h = handler(&f, "meetings.set_recording");
    let ada = owner(&f);
    let v = approved(view(
        meeting,
        agent_actor(ADA),
        json!({"action": "private", "changes": []}),
    ));
    let applied = apply(&*h, &ada, &v, 1).await.unwrap();
    assert!(f.svc.get(&owner(&f), "M-1").await.unwrap().row.private);

    // Applying again returns the recorded result before anything else, even without approval.
    let replay = {
        let mut unapproved = v.clone();
        unapproved.validated = None;
        apply(&*h, &ada, &unapproved, 1).await
    };
    // (The agent check comes first, so an unapproved replay is still refused.)
    assert!(replay.is_err());
    let again = apply(&*h, &ada, &v, 2).await.unwrap();
    assert_eq!(again, applied, "the recorded result is returned unchanged");

    // The meeting moved on (its title changed): the revert conflicts.
    f.svc
        .update_meeting(
            &ada,
            "M-1",
            wrapt_meetings_api::dto::PatchMeeting {
                title: Some("Renamed".into()),
                category: None,
                visibility: None,
            },
            None,
        )
        .await
        .unwrap();
    let call = RevertCall {
        view: &v,
        applied: &applied,
        attempt: Attempt(1),
    };
    assert!(matches!(
        h.revert(&ada, &call).await,
        Err(ApplyError::Conflict { .. })
    ));
}

#[tokio::test]
async fn ledger_fences_settles_and_returns_the_recorded_result() {
    let (f, meeting) = growth().await;
    let h = handler(&f, "meetings.add_draft");
    let ada = f.session(ADA, Role::Member);
    let v = approved(view(
        meeting,
        agent_actor(BEN),
        json!({"title": "T", "body_md": "B"}),
    ));

    // Settling an attempt that never ran fences it: the late apply is refused, nothing is written.
    assert_eq!(
        h.settle(v.id, Operation::Apply, Attempt(1)).await.unwrap(),
        Settled::NotApplied
    );
    assert_eq!(
        apply(&*h, &ada, &v, 1).await.unwrap_err(),
        ApplyError::Fenced
    );
    assert_eq!(f.count("meeting_draft").await, 0);

    // A later attempt applies; settle then reports the recorded result.
    let applied = apply(&*h, &ada, &v, 2).await.unwrap();
    assert_eq!(f.count("meeting_draft").await, 1);
    assert_eq!(
        h.settle(v.id, Operation::Apply, Attempt(2)).await.unwrap(),
        Settled::Applied(applied.clone())
    );
    // The same call again returns the same result and adds no second draft.
    assert_eq!(apply(&*h, &ada, &v, 3).await.unwrap(), applied);
    assert_eq!(f.count("meeting_draft").await, 1);
}

#[tokio::test]
async fn apply_add_draft_inserts_draft_listed_in_detail() {
    let (f, meeting) = growth().await;
    let h = handler(&f, "meetings.add_draft");
    let ada = f.session(ADA, Role::Member);
    let v = approved(view(
        meeting,
        agent_actor(BEN),
        json!({"title": "Follow-up", "body_md": "Thanks all."}),
    ));
    let validated = h
        .validate(
            &f.session(BEN, Role::Member),
            &view(
                meeting,
                agent_actor(BEN),
                json!({"title": "Follow-up", "body_md": "Thanks all."}),
            ),
            None,
        )
        .await
        .unwrap();
    assert_eq!(validated.policy_floor, Some(PolicyFloor::Review));
    assert_eq!(validated.fields, ["title", "body_md"]);

    // The owner accepted it with an edit of the title.
    let edits = json!({"title": "Follow-up to the growth team"});
    h.apply(
        &ada,
        &ApplyCall {
            view: &v,
            edits: Some(&edits),
            attempt: Attempt(1),
        },
    )
    .await
    .unwrap();
    let detail = f.svc.get(&ada, "M-1").await.unwrap();
    assert_eq!(detail.drafts.len(), 1);
    let draft = &detail.drafts[0];
    assert_eq!(draft.title, "Follow-up to the growth team");
    assert_eq!(draft.body_md, "Thanks all.");
    assert_eq!(draft.created_by.as_ref().unwrap().user_id, Some(user(BEN)));
    assert_eq!(draft.proposal_id, v.id.as_uuid());

    // The meeting's own ACL decides who reads it: a colleague of the meeting does, a guest and a
    // private meeting's outsiders do not.
    assert_eq!(
        f.svc
            .get(&f.session(BEN, Role::Member), "M-1")
            .await
            .unwrap()
            .drafts
            .len(),
        1
    );
    assert!(f.svc.get(&f.session(5, Role::Guest), "M-1").await.is_err());
    f.svc
        .update_meeting(
            &ada,
            "M-1",
            wrapt_meetings_api::dto::PatchMeeting {
                title: None,
                category: None,
                visibility: Some(wrapt_meetings_api::MeetingVisibility::Private),
            },
            None,
        )
        .await
        .unwrap();
    assert!(f.svc.get(&f.session(4, Role::Member), "M-1").await.is_err());

    // The diff names both fields.
    let diff = h.render_diff(&ada, &v).await.unwrap();
    assert!(matches!(diff, wrapt_shell_api::DiffDoc::EntityPatch { rows } if rows.len() == 2));

    // Bad drafts are refused at validate.
    for payload in [
        json!({"title": "", "body_md": "B"}),
        json!({"title": "T", "body_md": " "}),
        json!({"title": "T"}),
    ] {
        assert!(matches!(
            h.validate(&ada, &view(meeting, agent_actor(BEN), payload), None)
                .await,
            Err(ApplyError::Refused {
                code: ErrorCode::ValidationFailed,
                ..
            })
        ));
    }
}

#[tokio::test]
async fn revert_add_draft_removes_it() {
    let (f, meeting) = growth().await;
    let h = handler(&f, "meetings.add_draft");
    let ada = f.session(ADA, Role::Member);
    let v = approved(view(
        meeting,
        agent_actor(BEN),
        json!({"title": "T", "body_md": "B"}),
    ));
    let applied = apply(&*h, &ada, &v, 1).await.unwrap();
    assert_eq!(f.count("meeting_draft").await, 1);
    let call = RevertCall {
        view: &v,
        applied: &applied,
        attempt: Attempt(1),
    };
    let reverted = h.revert(&ada, &call).await.unwrap();
    assert_eq!(f.count("meeting_draft").await, 0);
    assert!(f.svc.get(&ada, "M-1").await.unwrap().drafts.is_empty());
    // Again: the recorded result, no error.
    assert_eq!(h.revert(&ada, &call).await.unwrap(), reverted);
}

/// Makes every write of a ledger result fail, as a crash between the change and the ledger would.
async fn break_ledger(f: &Fx) {
    sqlx::query(
        "CREATE OR REPLACE FUNCTION meetings.test_fail_ledger() RETURNS trigger LANGUAGE plpgsql AS \
         $$ BEGIN RAISE EXCEPTION 'ledger down'; END $$",
    )
    .execute(f.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "CREATE TRIGGER test_fail_ledger BEFORE UPDATE OF result ON meetings.apply_ledger \
         FOR EACH ROW EXECUTE FUNCTION meetings.test_fail_ledger()",
    )
    .execute(f.test.admin())
    .await
    .unwrap();
}

async fn mend_ledger(f: &Fx) {
    sqlx::query("DROP TRIGGER test_fail_ledger ON meetings.apply_ledger")
        .execute(f.test.admin())
        .await
        .unwrap();
}

#[tokio::test]
async fn set_recording_apply_is_atomic_with_its_ledger_row() {
    let (f, meeting) = growth().await;
    let h = handler(&f, "meetings.set_recording");
    let ada = owner(&f);
    let v = approved(view(
        meeting,
        agent_actor(ADA),
        json!({"action": "private", "changes": []}),
    ));

    // The ledger cannot record the result: the change must not stand without it.
    break_ledger(&f).await;
    assert!(apply(&*h, &ada, &v, 1).await.is_err());
    assert!(
        !f.svc.get(&ada, "M-1").await.unwrap().row.private,
        "the meeting changed although the ledger has no result"
    );
    assert_eq!(
        h.settle(v.id, Operation::Apply, Attempt(1)).await.unwrap(),
        Settled::NotApplied
    );

    // A retry applies once, with the right inverse.
    mend_ledger(&f).await;
    let applied = apply(&*h, &ada, &v, 2).await.unwrap();
    assert!(f.svc.get(&ada, "M-1").await.unwrap().row.private);
    assert_eq!(applied.inverse["recording"], "import");
    assert_eq!(applied.inverse["after"], "private");
    assert_eq!(
        h.settle(v.id, Operation::Apply, Attempt(2)).await.unwrap(),
        Settled::Applied(applied)
    );
}

#[tokio::test]
async fn set_recording_revert_is_atomic_with_its_ledger_row() {
    let (f, meeting) = growth().await;
    let h = handler(&f, "meetings.set_recording");
    let ada = owner(&f);
    let v = approved(view(
        meeting,
        agent_actor(ADA),
        json!({"action": "private", "changes": []}),
    ));
    let applied = apply(&*h, &ada, &v, 1).await.unwrap();
    let call = |n| RevertCall {
        view: &v,
        applied: &applied,
        attempt: Attempt(n),
    };

    break_ledger(&f).await;
    assert!(h.revert(&ada, &call(1)).await.is_err());
    assert!(
        f.svc.get(&ada, "M-1").await.unwrap().row.private,
        "the meeting was reverted although the ledger has no result"
    );
    assert_eq!(
        h.settle(v.id, Operation::Revert, Attempt(1)).await.unwrap(),
        Settled::NotApplied
    );

    mend_ledger(&f).await;
    let reverted = h.revert(&ada, &call(2)).await.unwrap();
    assert!(!f.svc.get(&ada, "M-1").await.unwrap().row.private);
    assert_eq!(
        h.settle(v.id, Operation::Revert, Attempt(2)).await.unwrap(),
        Settled::Reverted(reverted)
    );
}

/// The owner's metadata-only fallback for a private meeting keeps the project rules: a
/// former member of the meeting's project, though still on its access list, gets not found.
#[tokio::test]
async fn set_recording_on_a_private_meeting_keeps_the_project_check() {
    use super::project_reads::{Two, member, two};
    let t: Two = two().await;
    let id: Uuid = sqlx::query_scalar("SELECT id FROM meetings.meeting WHERE title = 'Alpha sync'")
        .fetch_one(t.f.test.admin())
        .await
        .unwrap();
    sqlx::query(
        "UPDATE meetings.meeting SET visibility = 'restricted', data_class = 'recordings.private', \
         acl_principals = ARRAY[$2::uuid], owner_user_id = $2 WHERE id = $1",
    )
    .bind(id)
    .bind(user(BEN).as_uuid())
    .execute(t.f.test.admin())
    .await
    .unwrap();
    let h = handler(&t.f, "meetings.set_recording");
    let v = view(
        id,
        agent_actor(BEN),
        json!({"action": "import", "changes": []}),
    );
    let former = member(&t.f, BEN, &[t.beta]);
    let error = h.validate(&former, &v, None).await.unwrap_err();
    assert!(
        matches!(&error, ApplyError::Refused { code, .. } if *code == ErrorCode::NotFound),
        "{error:?}"
    );
    // Still a member of alpha: the owner's metadata path works as before.
    let current = member(&t.f, BEN, &[t.alpha]);
    h.validate(&current, &v, None).await.unwrap();
}

#[tokio::test]
async fn a_share_proposal_applies_through_the_service_and_reverts() {
    let (f, meeting) = growth().await;
    let beta = super::project_reads::project(&f, "beta", false).await;
    let h = handler(&f, "meetings.share");
    let ada = owner(&f);
    let v = view(
        meeting,
        agent_actor(ADA),
        json!({"project": "beta", "changes": []}),
    );
    // An agent's proposal is floored at review and never applied without a person's approval.
    let agent = f.agent(ADA, &["meetings:write", "meetings:read"], &[]);
    let validated = h.validate(&agent, &v, None).await.unwrap();
    assert_eq!(validated.policy_floor, Some(PolicyFloor::Review));
    assert_eq!(validated.fields, ["shared_with"]);
    assert!(matches!(
        apply(&*h, &ada, &v, 1).await,
        Err(ApplyError::Refused {
            code: ErrorCode::Forbidden,
            ..
        })
    ));
    // A bad reviewer edit is refused.
    assert!(
        h.validate(&ada, &v, Some(&json!({"other": "x"})))
            .await
            .is_err()
    );

    let approved = approved(v);
    let applied = apply(&*h, &ada, &approved, 1).await.unwrap();
    let shared = |f: &Fx| {
        let pool = f.test.admin().clone();
        async move {
            sqlx::query_scalar::<_, Uuid>("SELECT project_id FROM meetings.meeting_project")
                .fetch_all(&pool)
                .await
                .unwrap()
        }
    };
    assert_eq!(shared(&f).await, vec![beta]);
    // The same attempt again returns the recorded result and shares nothing twice.
    let again = apply(&*h, &ada, &approved, 1).await.unwrap();
    assert_eq!(again.version, applied.version);
    assert_eq!(shared(&f).await, vec![beta]);

    let mut done = approved.clone();
    done.state = ProposalState::Applied;
    done.applied = Some(applied.clone());
    h.revert(
        &ada,
        &RevertCall {
            view: &done,
            applied: &applied,
            attempt: Attempt(1),
        },
    )
    .await
    .unwrap();
    assert!(shared(&f).await.is_empty());
    let diff = h.render_diff(&ada, &approved).await.unwrap();
    assert!(matches!(diff, wrapt_shell_api::DiffDoc::EntityPatch { .. }));
}

/// A share, its inverse and the ledger row commit together (ADR-0090), on apply and on
/// revert.
#[tokio::test]
async fn a_share_apply_and_revert_are_atomic_with_their_ledger_row() {
    let (f, meeting) = growth().await;
    let beta = super::project_reads::project(&f, "beta", false).await;
    let h = handler(&f, "meetings.share");
    let ada = owner(&f);
    let v = approved(view(
        meeting,
        agent_actor(ADA),
        json!({"project": "beta", "changes": []}),
    ));
    let shared = |f: &Fx| {
        let pool = f.test.admin().clone();
        async move {
            sqlx::query_scalar::<_, Uuid>("SELECT project_id FROM meetings.meeting_project")
                .fetch_all(&pool)
                .await
                .unwrap()
        }
    };

    break_ledger(&f).await;
    assert!(apply(&*h, &ada, &v, 1).await.is_err());
    assert!(
        shared(&f).await.is_empty(),
        "shared although the ledger has no result"
    );
    assert_eq!(
        h.settle(v.id, Operation::Apply, Attempt(1)).await.unwrap(),
        Settled::NotApplied
    );
    mend_ledger(&f).await;
    let applied = apply(&*h, &ada, &v, 2).await.unwrap();
    assert_eq!(applied.inverse["changed"], true, "the retry shares it");
    assert_eq!(shared(&f).await, vec![beta]);

    let mut done = v.clone();
    done.state = ProposalState::Applied;
    done.applied = Some(applied.clone());
    let call = |n| RevertCall {
        view: &done,
        applied: &applied,
        attempt: Attempt(n),
    };
    break_ledger(&f).await;
    assert!(h.revert(&ada, &call(1)).await.is_err());
    assert_eq!(
        shared(&f).await,
        vec![beta],
        "unshared although the ledger has no result"
    );
    assert_eq!(
        h.settle(v.id, Operation::Revert, Attempt(1)).await.unwrap(),
        Settled::NotApplied
    );
    mend_ledger(&f).await;
    h.revert(&ada, &call(2)).await.unwrap();
    assert!(shared(&f).await.is_empty());
}
