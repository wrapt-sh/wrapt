//! Built-in templates, starter tasks and the campaign's tasks.

use serde_json::json;
use wrapt_campaigns_api::{CampaignType, CampaignsError, NewCampaignTask};

use crate::support::{Fx, cmd, create, member};

fn task(v: serde_json::Value) -> NewCampaignTask {
    cmd(v)
}

#[tokio::test]
async fn eleven_built_in_templates_carry_the_mockup_values() {
    let fx = Fx::new().await;
    let all = fx.service.templates(&fx.cx(member(1))).await.unwrap();
    assert_eq!(all.len(), 11);
    assert_eq!(
        all.iter().map(|t| t.campaign_type).collect::<Vec<_>>(),
        CampaignType::ALL
    );
    assert!(
        all.iter()
            .all(|t| t.built_in && !t.milestone_tasks.is_empty())
    );
    let webinar = all
        .iter()
        .find(|t| t.campaign_type == CampaignType::Webinar)
        .unwrap();
    assert_eq!(webinar.channels, ["Email", "LinkedIn", "Landing page"]);
    assert_eq!(
        webinar.milestone_tasks,
        [
            "Build the landing page",
            "Write 3 reminder emails",
            "Record and publish the replay"
        ]
    );
    let goal = webinar.goal_suggestion.as_ref().unwrap();
    assert_eq!(
        (goal.metric_key.as_str(), goal.label.as_str()),
        ("MET-12", "Webinar registrations")
    );
    let other = all
        .iter()
        .find(|t| t.campaign_type == CampaignType::Other)
        .unwrap();
    assert!(other.channels.is_empty());
}

#[tokio::test]
async fn a_template_fills_only_the_fields_that_were_not_sent() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let templates = fx.service.templates(&cx).await.unwrap();
    let webinar = templates
        .iter()
        .find(|t| t.campaign_type == CampaignType::Webinar)
        .unwrap();
    let filled = fx
        .service
        .create(
            &cx,
            create(json!({"name": "From template", "template_id": webinar.id})),
        )
        .await
        .unwrap();
    assert_eq!(filled.campaign_type, CampaignType::Webinar);
    assert_eq!(filled.channels, ["Email", "LinkedIn", "Landing page"]);
    assert_eq!(filled.template_id, Some(webinar.id));
    let sent = fx
        .service
        .create(
            &cx,
            create(json!({"name": "Sent wins", "template_id": webinar.id, "type": "event", "channels": ["Podcast"]})),
        )
        .await
        .unwrap();
    assert_eq!(sent.campaign_type, CampaignType::Event);
    assert_eq!(sent.channels, ["Podcast"]);
}

#[tokio::test]
async fn seed_tasks_create_suggestions_with_the_campaign_as_source() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let templates = fx.service.templates(&cx).await.unwrap();
    let webinar = templates
        .iter()
        .find(|t| t.campaign_type == CampaignType::Webinar)
        .unwrap();
    let c = fx
        .service
        .create(
            &cx,
            create(json!({"name": "Seeded", "template_id": webinar.id, "seed_tasks": true})),
        )
        .await
        .unwrap();
    let created = fx.tasks.created();
    assert_eq!(created.len(), 3);
    for (body, title) in created.iter().zip(&webinar.milestone_tasks) {
        assert_eq!(body["title"], *title);
        assert_eq!(body["mode"], "suggest");
        assert_eq!(body["type"], "mkt");
        assert_eq!(body["source"]["ref"], c.key);
        assert_eq!(body["custom"]["campaign"], c.slug);
    }
    let rows = fx.service.tasks(&cx, &c.key).await.unwrap();
    assert_eq!(rows.len(), 3, "indexed at once");
    assert!(rows.iter().all(|r| r.status == "suggested"));

    // Without a template the built-in one of the type is used.
    let plain = fx
        .service
        .create(
            &cx,
            create(json!({"name": "Plain", "type": "pr", "seed_tasks": true})),
        )
        .await
        .unwrap();
    assert_eq!(fx.tasks.created().len(), 6);
    assert_eq!(fx.tasks.created()[3]["title"], "Write the pitch");
    assert_eq!(fx.service.tasks(&cx, &plain.key).await.unwrap().len(), 3);

    // Without seed_tasks nothing is created; a Tasks failure does not fail the campaign.
    fx.service
        .create(&cx, create(json!({"name": "None", "type": "pr"})))
        .await
        .unwrap();
    assert_eq!(fx.tasks.created().len(), 6);
    fx.tasks.fail_create(true);
    let survived = fx
        .service
        .create(
            &cx,
            create(json!({"name": "Survives", "type": "pr", "seed_tasks": true})),
        )
        .await
        .unwrap();
    assert!(
        fx.service
            .tasks(&cx, &survived.key)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_campaign_task_goes_through_tasks_and_only_marketing_tasks_carry_the_campaign() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.draft(&owner, "Tasks").await;
    let mkt = fx
        .service
        .add_task(
            &cx,
            &c.key,
            task(json!({"title": "Write the post", "due_date": "2026-11-20"})),
        )
        .await
        .unwrap();
    let dev = fx
        .service
        .add_task(
            &cx,
            &c.key,
            task(json!({"title": "Add the tracker", "type": "dev", "mode": "suggest"})),
        )
        .await
        .unwrap();
    let created = fx.tasks.created();
    assert_eq!(created[0]["type"], "mkt");
    assert_eq!(created[0]["custom"]["campaign"], c.slug);
    assert_eq!(created[0]["source"]["ref"], c.key);
    assert_eq!(created[0]["due_date"], "2026-11-20");
    assert_eq!(created[1]["type"], "dev");
    assert!(
        created[1]["custom"].as_object().unwrap().is_empty(),
        "no campaign field on a dev task"
    );
    assert_eq!(created[1]["mode"], "suggest");
    let rows = fx.service.tasks(&cx, &c.key).await.unwrap();
    let keys: Vec<_> = rows.iter().map(|r| r.task_key.clone()).collect();
    assert!(keys.contains(&mkt.task_key) && keys.contains(&dev.task_key));

    assert_eq!(
        fx.service
            .add_task(&fx.cx(member(2)), &c.key, task(json!({"title": "x"})))
            .await
            .unwrap_err(),
        CampaignsError::Forbidden
    );
    assert!(matches!(
        fx.service
            .add_task(&cx, &c.key, task(json!({"title": "  "})))
            .await,
        Err(CampaignsError::Invalid(_))
    ));
}

#[tokio::test]
async fn the_task_list_shows_only_tasks_the_caller_can_read() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.draft(&owner, "Visible").await;
    let open = fx
        .service
        .add_task(&cx, &c.key, task(json!({"title": "Open task"})))
        .await
        .unwrap();
    let hidden = fx
        .service
        .add_task(&cx, &c.key, task(json!({"title": "Private task"})))
        .await
        .unwrap();
    // The Tasks module narrows one task to the owner.
    let sys = wrapt_core::Ctx::system("campaigns.tests", fx.clock.clone());
    fx.deps
        .tasks
        .get()
        .unwrap()
        .set_source_acl(
            &sys,
            &hidden.task_key,
            &c.key,
            wrapt_tasks_api::SourceAcl {
                visibility: wrapt_tasks_api::TaskVisibility::Restricted,
                principals: vec![owner.user_id.as_uuid()],
            },
        )
        .await
        .unwrap();
    let other = fx.service.tasks(&fx.cx(member(2)), &c.key).await.unwrap();
    assert_eq!(
        other
            .iter()
            .map(|r| r.task_key.as_str())
            .collect::<Vec<_>>(),
        [open.task_key.as_str()]
    );
    assert_eq!(fx.service.tasks(&cx, &c.key).await.unwrap().len(), 2);
}

#[tokio::test]
async fn a_closed_campaign_refuses_every_ordinary_write_of_this_group() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.draft(&owner, "Closed").await;
    let e = fx
        .service
        .add_spend(
            &cx,
            &c.key,
            cmd(json!({"date": "2026-11-02", "amount": {"amount_minor": 1, "currency": "USD"}})),
        )
        .await
        .unwrap();
    let l = fx
        .service
        .add_link(&cx, &c.key, cmd(json!({"destination_url": "https://example.com/", "utm_source": "a", "utm_medium": "b"})))
        .await
        .unwrap()
        .link;
    fx.force_status(&c.key, "closed").await;
    let closed = CampaignsError::Closed;
    assert_eq!(
        fx.service
            .set_goal(&cx, &c.key, cmd(json!({"metric_key": "MET-1", "target": 1.0, "due_date": "2026-12-01", "reason": "x"})), None)
            .await
            .unwrap_err(),
        closed
    );
    assert_eq!(
        fx.service
            .add_link(&cx, &c.key, cmd(json!({"destination_url": "https://example.com/", "utm_source": "a", "utm_medium": "b"})))
            .await
            .unwrap_err(),
        closed
    );
    assert_eq!(
        fx.service
            .archive_link(&cx, &c.key, &l.code)
            .await
            .unwrap_err(),
        closed
    );
    assert_eq!(
        fx.service
            .add_spend(
                &cx,
                &c.key,
                cmd(
                    json!({"date": "2026-11-02", "amount": {"amount_minor": 1, "currency": "USD"}})
                )
            )
            .await
            .unwrap_err(),
        closed
    );
    assert_eq!(
        fx.service
            .edit_spend(&cx, &c.key, e.id, cmd(json!({"channel": "x"})), None)
            .await
            .unwrap_err(),
        closed
    );
    assert_eq!(
        fx.service
            .delete_spend(&cx, &c.key, e.id)
            .await
            .unwrap_err(),
        closed
    );
    assert_eq!(
        fx.service
            .waive_readout(
                &cx,
                &c.key,
                wrapt_campaigns_api::WindowKey::Launch30,
                cmd(json!({"reason": "x"}))
            )
            .await
            .unwrap_err(),
        closed
    );
    assert_eq!(
        fx.service
            .add_task(&cx, &c.key, task(json!({"title": "x"})))
            .await
            .unwrap_err(),
        closed
    );
    // Reads still work.
    assert_eq!(fx.service.spend(&cx, &c.key).await.unwrap().items.len(), 1);
}

#[tokio::test]
async fn a_template_goal_is_marked_measurable_only_when_the_metric_can_be_measured() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    // MET-12 is not in the catalog, MET-4 is but is not person-level, MET-3 is measurable.
    fx.catalog.set("MET-4", "Signups, qualified", 1);
    fx.shape.reject("MET-4", "a count of events, not people");
    fx.catalog.set("MET-3", "Signups", 1);
    let all = fx.service.templates(&cx).await.unwrap();
    let measurable = |t: CampaignType| {
        all.iter()
            .find(|x| x.campaign_type == t)
            .and_then(|x| x.goal_suggestion.as_ref())
            .map(|g| g.measurable)
    };
    assert_eq!(measurable(CampaignType::Webinar), Some(false));
    assert_eq!(measurable(CampaignType::ThoughtLeadership), Some(false));
    assert_eq!(measurable(CampaignType::Content), Some(true));
}

#[tokio::test]
async fn creating_from_a_template_without_a_goal_succeeds_and_the_draft_has_no_goal() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    fx.catalog.set("MET-4", "Signups, qualified", 1);
    fx.shape.reject("MET-4", "a count of events, not people");
    let all = fx.service.templates(&cx).await.unwrap();
    let t = all
        .iter()
        .find(|t| t.campaign_type == CampaignType::ThoughtLeadership)
        .unwrap();
    assert!(!t.goal_suggestion.as_ref().unwrap().measurable);
    let c = fx
        .service
        .create(&cx, create(json!({"name": "No goal", "template_id": t.id})))
        .await
        .unwrap();
    assert!(fx.service.goals(&cx, &c.key).await.unwrap().is_empty());
}
