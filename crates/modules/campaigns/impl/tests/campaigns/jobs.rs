//! `campaigns.propagate_acl` and `campaigns.cancel_tasks` (amendments A3 and A6), run through the
//! jobs registry with a fake Tasks service.

use serde_json::json;
use sqlx::Row;
use wrapt_campaigns::{CANCEL_TASKS, PROPAGATE_ACL};
use wrapt_campaigns_api::{
    LifecycleCommand as C, NewCampaignTask, OpenTasks, StopCampaign, StopReason,
};
use wrapt_core::principal::Principal;

use crate::support::tasks::CancelScript;
use crate::support::{Fx, cmd, member, patch};

fn task(title: &str) -> NewCampaignTask {
    cmd(json!({"title": title}))
}

async fn org_campaign_with_tasks(
    fx: &Fx,
    owner: &Principal,
) -> (wrapt_campaigns_api::Campaign, Vec<String>) {
    let c = fx.draft(owner, "Access").await;
    let cx = fx.cx(owner.clone());
    let mut keys = Vec::new();
    for t in ["First", "Second"] {
        keys.push(
            fx.service
                .add_task(&cx, &c.key, task(t))
                .await
                .unwrap()
                .task_key,
        );
    }
    (c, keys)
}

fn principals(fx: &Fx, key: &str) -> Vec<uuid::Uuid> {
    let mut p = fx.tasks.task(key).unwrap().principals;
    p.sort_unstable();
    p
}

fn sorted(ids: &[Principal]) -> Vec<uuid::Uuid> {
    let mut v: Vec<_> = ids.iter().map(|p| p.user_id.as_uuid()).collect();
    v.sort_unstable();
    v
}

#[tokio::test]
async fn restricting_a_campaign_narrows_its_tasks_and_removing_a_member_narrows_them_again() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let (c, keys) = org_campaign_with_tasks(&fx, &owner).await;

    fx.service
        .update(
            &cx,
            &c.key,
            patch(json!({"visibility": "restricted"})),
            None,
        )
        .await
        .unwrap();
    // Each change of the access has its own job (unique per generation); one run takes both.
    fx.service
        .update(
            &cx,
            &c.key,
            patch(json!({"team": [member(2).user_id]})),
            None,
        )
        .await
        .unwrap();
    assert_eq!(fx.jobs_of(PROPAGATE_ACL).await.len(), 2);
    let report = fx.run_jobs(false).await;
    assert_eq!(report.by_kind.get(PROPAGATE_ACL), Some(&2));
    let calls = fx.tasks.acl_calls().len();
    assert_eq!(
        calls,
        2 * keys.len(),
        "the second job found nothing to change"
    );
    for k in &keys {
        let t = fx.tasks.task(k).unwrap();
        assert_eq!(t.visibility, "restricted");
        assert_eq!(principals(&fx, k), sorted(&[owner.clone(), member(2)]));
        // A direct read by a non-member is a 404 now.
        assert!(
            fx.deps
                .tasks
                .get()
                .unwrap()
                .get(&fx.cx(member(4)), k)
                .await
                .is_err()
        );
        assert!(
            fx.deps
                .tasks
                .get()
                .unwrap()
                .get(&fx.cx(member(2)), k)
                .await
                .is_ok()
        );
    }

    // Removing the member narrows the tasks to the owner.
    fx.service
        .update(&cx, &c.key, patch(json!({"team": []})), None)
        .await
        .unwrap();
    fx.run_jobs(false).await;
    for k in &keys {
        assert_eq!(principals(&fx, k), sorted(std::slice::from_ref(&owner)));
        assert!(
            fx.deps
                .tasks
                .get()
                .unwrap()
                .get(&fx.cx(member(2)), k)
                .await
                .is_err()
        );
    }

    // Back to the organisation: the tasks are restored.
    fx.service
        .update(&cx, &c.key, patch(json!({"visibility": "org"})), None)
        .await
        .unwrap();
    fx.run_jobs(false).await;
    for k in &keys {
        let t = fx.tasks.task(k).unwrap();
        assert_eq!((t.visibility.as_str(), t.principals.len()), ("org", 0));
    }
}

#[tokio::test]
async fn a_rerun_changes_nothing_and_a_change_without_access_effect_queues_nothing() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let (c, keys) = org_campaign_with_tasks(&fx, &owner).await;
    fx.service
        .update(
            &cx,
            &c.key,
            patch(json!({"visibility": "restricted"})),
            None,
        )
        .await
        .unwrap();
    fx.run_jobs(false).await;
    let versions: Vec<_> = keys
        .iter()
        .map(|k| fx.tasks.task(k).unwrap().version)
        .collect();
    fx.enqueue(PROPAGATE_ACL, &c.key).await;
    fx.run_jobs(false).await;
    let after: Vec<_> = keys
        .iter()
        .map(|k| fx.tasks.task(k).unwrap().version)
        .collect();
    assert_eq!(versions, after, "the second run found nothing to change");

    let before = fx.jobs_of(PROPAGATE_ACL).await.len();
    fx.service
        .update(&cx, &c.key, patch(json!({"name": "Renamed"})), None)
        .await
        .unwrap();
    assert_eq!(fx.jobs_of(PROPAGATE_ACL).await.len(), before);
}

#[tokio::test]
async fn a_task_that_fails_to_narrow_is_retried_until_the_tasks_agree() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let (c, keys) = org_campaign_with_tasks(&fx, &owner).await;
    fx.tasks.fail_acl_for(&keys[1]);
    fx.service
        .update(
            &cx,
            &c.key,
            patch(json!({"visibility": "restricted"})),
            None,
        )
        .await
        .unwrap();
    let first = fx.run_jobs(false).await;
    assert_eq!(first.retried, 1);
    assert_eq!(fx.tasks.task(&keys[0]).unwrap().visibility, "restricted");
    assert_eq!(
        fx.tasks.task(&keys[1]).unwrap().visibility,
        "org",
        "still open"
    );
    fx.tasks.heal_acl();
    fx.run_jobs(true).await;
    assert_eq!(fx.tasks.task(&keys[1]).unwrap().visibility, "restricted");
}

fn stop(open: OpenTasks) -> C {
    C::Stop(StopCampaign {
        reason: StopReason::Budget,
        note: None,
        open_tasks: open,
    })
}

async fn pending(fx: &Fx, key: &str) -> bool {
    sqlx::query("SELECT stop_cancel_pending AS p FROM campaigns.campaign WHERE number = $1")
        .bind(key.trim_start_matches("MC-").parse::<i64>().unwrap())
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
        .get("p")
}

#[tokio::test]
async fn stopping_with_cancel_cancels_the_open_tasks_and_clears_the_flag() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let live = fx.live(&owner, "Cancel").await;
    let keys: Vec<String> = {
        let mut v = Vec::new();
        for t in ["A", "B"] {
            v.push(
                fx.service
                    .add_task(&cx, &live.key, task(t))
                    .await
                    .unwrap()
                    .task_key,
            );
        }
        v
    };
    fx.service
        .act(&cx, &live.key, stop(OpenTasks::Cancel), None)
        .await
        .unwrap();
    assert!(pending(&fx, &live.key).await);
    assert_eq!(fx.jobs_of(CANCEL_TASKS).await.len(), 1);
    fx.run_jobs(false).await;
    assert!(!pending(&fx, &live.key).await);
    for k in &keys {
        assert_eq!(fx.tasks.task(k).unwrap().status, "canceled");
    }
    let calls = fx.tasks.cancel_calls();
    assert_eq!(
        calls,
        [(live.key.clone(), owner.user_id)],
        "cancelled as the person who stopped it"
    );
}

#[tokio::test]
async fn stopping_with_keep_leaves_the_tasks_alone() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let live = fx.live(&owner, "Keep").await;
    let k = fx
        .service
        .add_task(&cx, &live.key, task("A"))
        .await
        .unwrap()
        .task_key;
    fx.service
        .act(&cx, &live.key, stop(OpenTasks::Keep), None)
        .await
        .unwrap();
    assert!(!pending(&fx, &live.key).await);
    assert!(fx.jobs_of(CANCEL_TASKS).await.is_empty());
    fx.run_jobs(false).await;
    assert_eq!(fx.tasks.task(&k).unwrap().status, "todo");
    assert!(fx.tasks.cancel_calls().is_empty());
}

#[tokio::test]
async fn a_partial_failure_keeps_the_flag_until_a_retry_finishes_the_job() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let live = fx.live(&owner, "Retry").await;
    let keys: Vec<String> = {
        let mut v = Vec::new();
        for t in ["A", "B"] {
            v.push(
                fx.service
                    .add_task(&cx, &live.key, task(t))
                    .await
                    .unwrap()
                    .task_key,
            );
        }
        v
    };
    // First attempt: Tasks is down. Second: one task stays open. Third: done.
    fx.tasks
        .script_cancel(&[CancelScript::Fail, CancelScript::Partial]);
    fx.service
        .act(&cx, &live.key, stop(OpenTasks::Cancel), None)
        .await
        .unwrap();
    let first = fx.run_jobs(false).await;
    assert_eq!(first.retried, 1);
    assert!(
        pending(&fx, &live.key).await,
        "the flag survives a failed attempt"
    );
    fx.run_jobs(true).await;
    assert!(!pending(&fx, &live.key).await);
    assert_eq!(fx.tasks.cancel_calls().len(), 3);
    for k in &keys {
        assert_eq!(fx.tasks.task(k).unwrap().status, "canceled");
    }
}

#[tokio::test]
async fn a_replayed_stop_re_enqueues_the_job_while_the_flag_is_set() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let live = fx.live(&owner, "Replay").await;
    let k = fx
        .service
        .add_task(&cx, &live.key, task("A"))
        .await
        .unwrap()
        .task_key;
    fx.service
        .act(&cx, &live.key, stop(OpenTasks::Cancel), None)
        .await
        .unwrap();
    // The first job is lost (its worker died, its row was purged): only the flag remains.
    sqlx::query("DELETE FROM jobs.job WHERE kind = $1")
        .bind(CANCEL_TASKS)
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert!(fx.jobs_of(CANCEL_TASKS).await.is_empty());
    fx.service
        .act(&cx, &live.key, stop(OpenTasks::Cancel), None)
        .await
        .unwrap();
    assert_eq!(fx.jobs_of(CANCEL_TASKS).await.len(), 1);
    fx.run_jobs(false).await;
    assert_eq!(fx.tasks.task(&k).unwrap().status, "canceled");
    assert!(!pending(&fx, &live.key).await);
    // With the flag clear a replay queues nothing.
    fx.service
        .act(&cx, &live.key, stop(OpenTasks::Cancel), None)
        .await
        .unwrap();
    assert!(fx.jobs_of(CANCEL_TASKS).await.len() <= 1);
    let _ = (1, member(1));
}

#[tokio::test]
async fn an_archived_task_is_narrowed_too() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let (c, keys) = org_campaign_with_tasks(&fx, &owner).await;
    // The first task is archived: Tasks keeps it, the index drops it.
    fx.tasks.archive_task(&keys[0]);
    fx.task_event("tasks.task.archived", &keys[0]).await;
    assert_eq!(fx.indexed(&c.key).await, [keys[1].clone()]);

    fx.service
        .update(
            &cx,
            &c.key,
            patch(json!({"visibility": "restricted"})),
            None,
        )
        .await
        .unwrap();
    fx.run_jobs(false).await;
    for k in &keys {
        assert_eq!(fx.tasks.task(k).unwrap().visibility, "restricted", "{k}");
        assert!(
            fx.deps
                .tasks
                .get()
                .unwrap()
                .get(&fx.cx(member(4)), k)
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn a_task_indexed_after_the_restriction_is_narrowed_by_the_consumer() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let (c, _keys) = org_campaign_with_tasks(&fx, &owner).await;
    fx.service
        .update(
            &cx,
            &c.key,
            patch(json!({"visibility": "restricted"})),
            None,
        )
        .await
        .unwrap();
    fx.run_jobs(false).await;
    // Another producer files a task for the campaign after the job ran, as an org task.
    let late = fx.tasks.add(&c.key, "Filed late", "todo");
    assert_eq!(fx.tasks.task(&late).unwrap().visibility, "org");
    fx.task_event("tasks.task.created", &late).await;
    assert!(fx.indexed(&c.key).await.contains(&late));
    fx.run_jobs(false).await;
    let t = fx.tasks.task(&late).unwrap();
    assert_eq!(t.visibility, "restricted");
    assert_eq!(principals(&fx, &late), sorted(std::slice::from_ref(&owner)));
    // An org campaign does not touch what it indexes.
    let open = fx.draft(&owner, "Open").await;
    let other = fx.tasks.add(&open.key, "Filed", "todo");
    fx.task_event("tasks.task.created", &other).await;
    fx.run_jobs(false).await;
    assert_eq!(fx.tasks.task(&other).unwrap().visibility, "org");
}

async fn generations(fx: &Fx, key: &str) -> (i64, i64) {
    let row = sqlx::query(
        "SELECT acl_generation AS g, acl_propagated_generation AS p FROM campaigns.campaign WHERE number = $1",
    )
    .bind(key.trim_start_matches("MC-").parse::<i64>().unwrap())
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    (row.get("g"), row.get("p"))
}

#[tokio::test]
async fn an_access_change_made_while_a_job_runs_still_gets_applied() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let (c, keys) = org_campaign_with_tasks(&fx, &owner).await;
    assert_eq!(generations(&fx, &c.key).await, (0, 0));
    fx.service
        .update(
            &cx,
            &c.key,
            patch(json!({"visibility": "restricted"})),
            None,
        )
        .await
        .unwrap();
    assert_eq!(generations(&fx, &c.key).await, (1, 0));
    // The first job is running and has already taken its last look at the access.
    sqlx::query("UPDATE jobs.job SET state = 'running' WHERE kind = $1")
        .bind(PROPAGATE_ACL)
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx.service
        .update(
            &cx,
            &c.key,
            patch(json!({"team": [member(2).user_id]})),
            None,
        )
        .await
        .unwrap();
    assert_eq!(generations(&fx, &c.key).await, (2, 0));
    assert_eq!(
        fx.jobs_of(PROPAGATE_ACL).await.len(),
        2,
        "the change is not deduplicated against the running job"
    );
    fx.run_jobs(false).await;
    for k in &keys {
        assert_eq!(principals(&fx, k), sorted(&[owner.clone(), member(2)]));
    }
    assert_eq!(generations(&fx, &c.key).await, (2, 2));
}

/// Seeds users 100..100+n as ordinary members.
async fn more_people(fx: &Fx, n: u128) -> Vec<wrapt_core::id::UserId> {
    let emails: Vec<String> = (0..n).map(|i| format!("extra{i}@wrapt.example")).collect();
    let handles: Vec<String> = (0..n).map(|i| format!("@extra{i}")).collect();
    let seeds: Vec<_> = (0..n)
        .map(|i| wrapt_identity::SeedUser {
            id: crate::support::user(100 + i),
            email: &emails[usize::try_from(i).unwrap()],
            handle: &handles[usize::try_from(i).unwrap()],
            display_name: "Fictional person",
            role: wrapt_core::principal::Role::Member,
        })
        .collect();
    fx.deps.identity.seed_users(&seeds).await.unwrap();
    (0..n).map(|i| crate::support::user(100 + i)).collect()
}

#[tokio::test]
async fn a_restriction_tasks_cannot_hold_is_refused_before_it_commits() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let (c, keys) = org_campaign_with_tasks(&fx, &owner).await;
    let people = more_people(&fx, 100).await;
    // 100 team members and the owner are 101 principals: Tasks holds at most 100.
    let team: Vec<_> = people.iter().map(ToString::to_string).collect();
    let too_many = fx
        .service
        .update(
            &cx,
            &c.key,
            patch(json!({"team": team, "visibility": "restricted"})),
            None,
        )
        .await;
    let Err(wrapt_campaigns_api::CampaignsError::Invalid(problems)) = too_many else {
        panic!("expected an Invalid error");
    };
    assert_eq!(problems[0].code, "acl_too_large");
    assert_eq!(problems[0].pointer, "/team");
    let now = fx.service.campaign(&cx, &c.key).await.unwrap();
    assert_eq!(now.visibility, wrapt_campaigns_api::Visibility::Org);
    assert!(fx.jobs_of(PROPAGATE_ACL).await.is_empty());
    // 99 members and the owner are exactly 100.
    let team: Vec<_> = people.iter().take(99).map(ToString::to_string).collect();
    fx.service
        .update(
            &cx,
            &c.key,
            patch(json!({"team": team, "visibility": "restricted"})),
            None,
        )
        .await
        .unwrap();
    fx.run_jobs(false).await;
    for k in &keys {
        assert_eq!(fx.tasks.task(k).unwrap().principals.len(), 100);
    }
    // An organisation campaign can have any team: nothing is copied.
    fx.service
        .update(&cx, &c.key, patch(json!({"visibility": "org"})), None)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_task_moved_away_is_skipped_but_any_other_refusal_fails_the_job() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let (c, keys) = org_campaign_with_tasks(&fx, &owner).await;
    let third = fx
        .service
        .add_task(&cx, &c.key, task("Third"))
        .await
        .unwrap()
        .task_key;
    fx.tasks.detach(&keys[0]);
    fx.tasks.reject_acl_for(&third);
    fx.service
        .update(
            &cx,
            &c.key,
            patch(json!({"visibility": "restricted"})),
            None,
        )
        .await
        .unwrap();
    let first = fx.run_jobs(false).await;
    assert_eq!(first.retried, 1, "a refused ACL is not a success");
    assert_eq!(fx.tasks.task(&keys[1]).unwrap().visibility, "restricted");
    assert_eq!(
        fx.tasks.task(&keys[0]).unwrap().visibility,
        "org",
        "moved away: left alone"
    );
    assert_eq!(fx.tasks.task(&third).unwrap().visibility, "org");
}
