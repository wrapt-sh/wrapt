//! Create, read, list, patch and delete of campaigns.

use serde_json::json;
use sqlx::Row;
use wrapt_campaigns_api::{CampaignStatus, CampaignsError, Visibility, WriteOutcome};
use wrapt_core::query::QueryRequest;
use wrapt_http::query::QueryResult;

use crate::support::{Fx, admin, create, guest, member, patch, user, version};

fn items(r: QueryResult<wrapt_campaigns_api::Campaign>) -> Vec<String> {
    match r {
        QueryResult::Page(p) => p.items.into_iter().map(|c| c.key).collect(),
        QueryResult::Grouped(_) => panic!("a flat page"),
    }
}

async fn list(fx: &Fx, who: wrapt_core::principal::Principal, q: serde_json::Value) -> Vec<String> {
    let request: QueryRequest = serde_json::from_value(q).unwrap();
    items(
        wrapt_campaigns::list(fx.deps.clone(), &fx.cx(who), request)
            .await
            .unwrap(),
    )
}

#[tokio::test]
async fn a_member_creates_a_draft_owned_by_themselves() {
    let fx = Fx::new().await;
    let c = fx
        .service
        .create(
            &fx.cx(member(2)),
            create(json!({"name": "  Spring Webinar  "})),
        )
        .await
        .unwrap();
    assert_eq!(c.name, "Spring Webinar");
    assert_eq!(c.slug, "spring-webinar");
    assert_eq!(c.status, CampaignStatus::Draft);
    assert_eq!(c.owner.id, user(2));
    assert_eq!(c.owner.name, "Fictional person", "names, never bare ids");
    assert_eq!(c.visibility, Visibility::Org);
    assert!(c.spend_total.is_none() && c.team.is_empty() && c.goal.is_none());
    assert_eq!(c.allowed_actions, ["plan"]);
    assert_eq!(c.version.get(), 1);
    assert_eq!(fx.event_count("campaigns.campaign.created").await, 1);
}

#[tokio::test]
async fn guests_cannot_create_and_everyone_else_can() {
    let fx = Fx::new().await;
    let err = fx
        .service
        .create(&fx.cx(guest(3)), create(json!({"name": "Nope"})))
        .await
        .unwrap_err();
    assert_eq!(err, CampaignsError::Forbidden);
    for p in [member(1), admin(2)] {
        fx.service
            .create(&fx.cx(p), create(json!({"name": "Fine"})))
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn slugs_are_unique_and_derived_ones_count_up() {
    let fx = Fx::new().await;
    let a = fx.draft(&member(1), "Launch day").await;
    let b = fx.draft(&member(2), "Launch day").await;
    let c = fx.draft(&member(2), "Launch day").await;
    assert_eq!(
        (a.slug.as_str(), b.slug.as_str(), c.slug.as_str()),
        ("launch-day", "launch-day-2", "launch-day-3")
    );
    let cx = fx.cx(member(1));
    assert_eq!(
        fx.service
            .create(&cx, create(json!({"name": "Other", "slug": "launch-day"})))
            .await
            .unwrap_err(),
        CampaignsError::SlugTaken
    );
    let bad = fx
        .service
        .create(&cx, create(json!({"name": "Other", "slug": "Bad Slug"})))
        .await
        .unwrap_err();
    assert!(matches!(bad, CampaignsError::Invalid(_)), "{bad:?}");
    let ok = fx
        .service
        .create(&cx, create(json!({"name": "Other", "slug": "chosen-slug"})))
        .await
        .unwrap();
    assert_eq!(ok.slug, "chosen-slug");
}

#[tokio::test]
async fn create_validates_its_input() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    for body in [
        json!({"name": "   "}),
        json!({"name": "x".repeat(201)}),
        json!({"name": "Ok", "start": "2026-12-01", "end": "2026-11-01"}),
        json!({"name": "Ok", "budget_planned": {"amount_minor": -1, "currency": "USD"}}),
        json!({"name": "Ok", "budget_planned": {"amount_minor": 1, "currency": "usd"}}),
        json!({"name": "Ok", "channels": [""]}),
        json!({"name": "Ok", "owner": user(3).as_uuid()}),
        json!({"name": "Ok", "owner": uuid::Uuid::now_v7()}),
        json!({"name": "Ok", "template_id": uuid::Uuid::now_v7()}),
        json!({"name": "Ok", "links": [{"destination_url": "ftp://example.com", "utm_source": "a", "utm_medium": "b"}]}),
    ] {
        let err = fx.service.create(&cx, create(body.clone())).await;
        // User 3 is a guest but still an active user; the others are refused as invalid.
        if body.get("owner") == Some(&json!(user(3).as_uuid())) {
            assert!(err.is_ok(), "{body}");
        } else {
            assert!(
                matches!(err, Err(CampaignsError::Invalid(_))),
                "{body}: {err:?}"
            );
        }
    }
}

#[tokio::test]
async fn create_with_a_goal_checks_the_catalog() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let c = fx
        .service
        .create(
            &cx,
            create(json!({"name": "Goal", "goal": {"metric_key": "MET-1", "target": 50.0, "due_date": "2026-12-31"}})),
        )
        .await
        .unwrap();
    let g = c.goal.unwrap();
    assert_eq!(
        (g.version, g.metric_key.as_str(), g.metric_name.as_str()),
        (1, "MET-1", "Qualified leads")
    );
    assert_eq!(
        (g.target, g.window_days, g.metric_version),
        (50.0, 30, None)
    );
    assert_eq!(g.set_by.id, user(1));
    assert_eq!(fx.event_count("campaigns.goal.set").await, 1);
    let err = fx
        .service
        .create(
            &cx,
            create(json!({"name": "Goal 2", "goal": {"metric_key": "MET-99", "target": 1.0, "due_date": "2026-12-31"}})),
        )
        .await
        .unwrap_err();
    assert_eq!(err, CampaignsError::UnknownMetric);
    let err = fx
        .service
        .create(
            &cx,
            create(json!({"name": "Goal 3", "goal": {"metric_key": "MET-1", "target": 1.0, "due_date": "2026-12-31", "window_days": 45}})),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, CampaignsError::Invalid(_)));
}

#[tokio::test]
async fn a_template_fills_only_what_was_not_sent() {
    let fx = Fx::new().await;
    let id = uuid::Uuid::now_v7();
    sqlx::query(
        "INSERT INTO campaigns.template (id, type, label, channels, built_in, created_at) \
         VALUES ($1, 'webinar', 'Webinar', ARRAY['zoom', 'email'], false, now())",
    )
    .bind(id)
    .execute(fx.test.admin())
    .await
    .unwrap();
    let cx = fx.cx(member(1));
    let c = fx
        .service
        .create(
            &cx,
            create(json!({"name": "From template", "template_id": id})),
        )
        .await
        .unwrap();
    assert_eq!(c.campaign_type, wrapt_campaigns_api::CampaignType::Webinar);
    assert_eq!(c.channels, ["zoom", "email"]);
    assert_eq!(c.template_id, Some(id));
    let d = fx
        .service
        .create(
            &cx,
            create(json!({"name": "Overridden", "template_id": id, "type": "event", "channels": ["linkedin"]})),
        )
        .await
        .unwrap();
    assert_eq!(d.campaign_type, wrapt_campaigns_api::CampaignType::Event);
    assert_eq!(d.channels, ["linkedin"]);
}

#[tokio::test]
async fn get_accepts_a_key_or_an_id_and_hides_what_does_not_exist() {
    let fx = Fx::new().await;
    let c = fx.draft(&member(1), "Findable").await;
    let cx = fx.cx(member(2));
    assert_eq!(fx.service.campaign(&cx, &c.key).await.unwrap().id, c.id);
    assert_eq!(
        fx.service
            .campaign(&cx, &c.id.as_uuid().to_string())
            .await
            .unwrap()
            .key,
        c.key
    );
    for bad in [
        "MC-9999",
        "mc-1",
        "MC-01",
        "T-1",
        "nonsense",
        &uuid::Uuid::now_v7().to_string(),
    ] {
        assert_eq!(
            fx.service.campaign(&cx, bad).await.unwrap_err(),
            CampaignsError::NotFound,
            "{bad}"
        );
    }
}

#[tokio::test]
async fn a_restricted_campaign_is_member_only() {
    let fx = Fx::new().await;
    let owner = member(1);
    let c = fx
        .service
        .create(
            &fx.cx(owner.clone()),
            create(json!({"name": "Secret", "visibility": "restricted"})),
        )
        .await
        .unwrap();
    assert_eq!(c.visibility, Visibility::Restricted);
    // Other members and administrators outside the ACL get a 404, not a 403.
    for p in [member(2), admin(4), guest(3)] {
        assert_eq!(
            fx.service.campaign(&fx.cx(p), &c.key).await.unwrap_err(),
            CampaignsError::NotFound
        );
    }
    assert_eq!(list(&fx, member(2), json!({})).await, Vec::<String>::new());
    assert_eq!(
        list(&fx, owner.clone(), json!({})).await,
        vec![c.key.clone()]
    );
    // The team joins the ACL.
    let owner_cx = fx.cx(owner);
    fx.service
        .update(
            &owner_cx,
            &c.key,
            patch(json!({"team": [user(2).as_uuid()]})),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        fx.service
            .campaign(&fx.cx(member(2)), &c.key)
            .await
            .unwrap()
            .team[0]
            .id,
        user(2)
    );
    assert_eq!(list(&fx, member(2), json!({})).await, vec![c.key.clone()]);
    // Dropping the team and going back to org opens it to everyone.
    fx.service
        .update(
            &owner_cx,
            &c.key,
            patch(json!({"team": [], "visibility": "org"})),
            None,
        )
        .await
        .unwrap();
    assert!(fx.service.campaign(&fx.cx(member(5)), &c.key).await.is_ok());
}

#[tokio::test]
async fn list_filters_sorts_groups_and_pages() {
    let fx = Fx::new().await;
    let a = fx.draft(&member(1), "Alpha").await;
    let b = fx.live(&member(2), "Beta").await;
    let c = fx.draft(&member(2), "Gamma").await;
    let all = list(
        &fx,
        member(5),
        json!({"sort": [{"field": "name", "dir": "asc"}]}),
    )
    .await;
    assert_eq!(all, [a.key.clone(), b.key.clone(), c.key.clone()]);
    assert_eq!(
        list(
            &fx,
            member(5),
            json!({"filter": {"field": "status", "op": "eq", "value": "live"}})
        )
        .await,
        vec![b.key.clone()]
    );
    assert_eq!(
        list(&fx, member(2), json!({"filter": {"field": "mine", "op": "eq", "value": true}, "sort": [{"field": "name", "dir": "asc"}]}))
            .await,
        [b.key.clone(), c.key.clone()]
    );
    assert_eq!(
        list(
            &fx,
            member(5),
            json!({"filter": {"field": "owner", "op": "eq", "value": user(1).as_uuid()}})
        )
        .await,
        vec![a.key.clone()]
    );
    assert_eq!(
        list(&fx, member(5), json!({"text": "gamma"})).await,
        vec![c.key.clone()]
    );
    let page = list(
        &fx,
        member(5),
        json!({"limit": 2, "sort": [{"field": "name", "dir": "asc"}]}),
    )
    .await;
    assert_eq!(page.len(), 2);
    let grouped = wrapt_campaigns::list(
        fx.deps.clone(),
        &fx.cx(member(5)),
        serde_json::from_value(json!({"group_by": {"field": "status"}})).unwrap(),
    )
    .await
    .unwrap();
    let QueryResult::Grouped(g) = grouped else {
        panic!("grouped")
    };
    let counts: Vec<u64> = g.groups.iter().map(|g| g.count).collect();
    assert_eq!(counts.iter().sum::<u64>(), 3);
    assert_eq!(g.groups.len(), 2);
}

#[tokio::test]
async fn patch_changes_fields_bumps_the_version_and_emits_the_diff() {
    let fx = Fx::new().await;
    let c = fx.draft(&member(1), "Original").await;
    let cx = fx.cx(member(1));
    let WriteOutcome::Applied(u) = fx
        .service
        .update(
            &cx,
            &c.key,
            patch(json!({
                "name": "Renamed", "audience": "Developers", "channels": ["linkedin", "email", "linkedin"],
                "start": "2026-11-02", "end": "2026-11-20",
                "budget_planned": {"amount_minor": 500000, "currency": "USD"},
                "description": {"type": "doc", "content": []},
                "links": [{"url": "https://example.com/brief", "title": "Brief", "kind": "brief"}],
                "type": "webinar"
            })),
            version(&c),
        )
        .await
        .unwrap()
    else {
        panic!("applied")
    };
    assert_eq!(u.version.get(), 2);
    assert_eq!(u.name, "Renamed");
    assert_eq!(u.channels, ["linkedin", "email"]);
    assert_eq!(u.budget_planned.unwrap().amount_minor, 500_000);
    assert_eq!(u.links[0].title, "Brief");
    assert_eq!(u.campaign_type, wrapt_campaigns_api::CampaignType::Webinar);
    let ev = fx.events("campaigns.campaign.updated").await;
    assert_eq!(ev.len(), 1);
    use sqlx::Row;
    let payload: serde_json::Value = ev[0].get("payload");
    let changes = payload["changes"].as_object().unwrap();
    assert!(changes.contains_key("name") && changes.contains_key("budget_planned"));
    assert_eq!(
        changes["name"],
        json!({"from": "Original", "to": "Renamed"})
    );
    // The graph title follows the name.
    let title: String = sqlx::query_scalar("SELECT title FROM graph.entity WHERE id = $1")
        .bind(c.id.as_uuid())
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(title, "Renamed");
    // Dates and budget can be cleared.
    let u = fx
        .service
        .update(
            &cx,
            &c.key,
            patch(json!({"end": null, "budget_planned": null, "description": null})),
            None,
        )
        .await
        .unwrap()
        .applied()
        .unwrap();
    assert!(u.end.is_none() && u.budget_planned.is_none() && u.description.is_none());
}

#[tokio::test]
async fn an_empty_or_identical_patch_writes_nothing() {
    let fx = Fx::new().await;
    let c = fx.draft(&member(1), "Quiet").await;
    let cx = fx.cx(member(1));
    for body in [json!({}), json!({"name": "Quiet"})] {
        let u = fx
            .service
            .update(&cx, &c.key, patch(body), version(&c))
            .await
            .unwrap()
            .applied()
            .unwrap();
        assert_eq!(u.version, c.version);
    }
    assert_eq!(fx.event_count("campaigns.campaign.updated").await, 0);
}

#[tokio::test]
async fn a_stale_if_match_is_a_version_conflict() {
    let fx = Fx::new().await;
    let c = fx.draft(&member(1), "Versioned").await;
    let cx = fx.cx(member(1));
    fx.service
        .update(&cx, &c.key, patch(json!({"audience": "A"})), version(&c))
        .await
        .unwrap();
    let err = fx
        .service
        .update(&cx, &c.key, patch(json!({"audience": "B"})), version(&c))
        .await
        .unwrap_err();
    assert_eq!(
        err,
        CampaignsError::VersionConflict {
            current: wrapt_core::Version::try_from(2).unwrap()
        }
    );
}

#[tokio::test]
async fn only_the_owner_the_team_and_admins_edit() {
    let fx = Fx::new().await;
    let c = fx.draft(&member(1), "Edited by few").await;
    let owner_cx = fx.cx(member(1));
    fx.service
        .update(
            &owner_cx,
            &c.key,
            patch(json!({"team": [user(2).as_uuid()]})),
            None,
        )
        .await
        .unwrap();
    for (who, ok) in [
        (member(1), true),
        (member(2), true),
        (admin(4), true),
        (member(5), false),
    ] {
        let r = fx
            .service
            .update(&fx.cx(who), &c.key, patch(json!({"audience": "x"})), None)
            .await;
        if ok {
            assert!(r.is_ok());
        } else {
            assert_eq!(r.unwrap_err(), CampaignsError::Forbidden);
        }
    }
    // A viewer can still read it.
    assert!(fx.service.campaign(&fx.cx(member(5)), &c.key).await.is_ok());
}

#[tokio::test]
async fn the_type_changes_only_in_draft_and_the_slug_locks_after_planning() {
    let fx = Fx::new().await;
    let c = fx.planned(&member(1), "Locks").await;
    let cx = fx.cx(member(1));
    let err = fx
        .service
        .update(&cx, &c.key, patch(json!({"type": "event"})), None)
        .await
        .unwrap_err();
    assert!(matches!(err, CampaignsError::Invalid(_)));
    // Planned: the slug may still change; live: it may not.
    let u = fx
        .service
        .update(&cx, &c.key, patch(json!({"slug": "new-slug"})), None)
        .await
        .unwrap()
        .applied()
        .unwrap();
    assert_eq!(u.slug, "new-slug");
    let other = fx.draft(&member(2), "Another").await;
    assert_eq!(
        fx.service
            .update(&cx, &c.key, patch(json!({"slug": other.slug})), None)
            .await
            .unwrap_err(),
        CampaignsError::SlugTaken
    );
    fx.service
        .act(
            &cx,
            &c.key,
            wrapt_campaigns_api::LifecycleCommand::Launch,
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        fx.service
            .update(&cx, &c.key, patch(json!({"slug": "later-slug"})), None)
            .await
            .unwrap_err(),
        CampaignsError::SlugLocked
    );
    // A tracked link locks the slug of a draft as well.
    let d = fx.draft(&member(1), "Linked draft").await;
    sqlx::query(
        "INSERT INTO campaigns.tracked_link (id, campaign_id, code, destination_url, utm_source, utm_medium, \
         utm_campaign, utm_content, created_at, created_by) \
         VALUES ($1, $2, 'abc123', 'https://example.com', 'x', 'y', 'linked-draft', 'abc123', now(), $3)",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(d.id.as_uuid())
    .bind(user(1).as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        fx.service
            .update(&cx, &d.key, patch(json!({"slug": "unlinked-slug"})), None)
            .await
            .unwrap_err(),
        CampaignsError::SlugLocked
    );
}

#[tokio::test]
async fn only_an_administrator_deletes_and_the_row_leaves_every_read() {
    let fx = Fx::new().await;
    let c = fx.draft(&member(1), "Short lived").await;
    // The owner is not enough.
    assert_eq!(
        fx.service
            .delete(&fx.cx(member(1)), &c.key, None)
            .await
            .unwrap_err(),
        CampaignsError::NotAdmin
    );
    let stale = wrapt_core::Version::try_from(7).ok();
    assert!(matches!(
        fx.service
            .delete(&fx.cx(admin(2)), &c.key, stale)
            .await
            .unwrap_err(),
        CampaignsError::VersionConflict { .. }
    ));
    fx.service
        .delete(&fx.cx(admin(2)), &c.key, version(&c))
        .await
        .unwrap();
    assert_eq!(fx.event_count("campaigns.campaign.deleted").await, 1);
    for who in [member(1), admin(2)] {
        assert_eq!(
            fx.service.campaign(&fx.cx(who), &c.key).await.unwrap_err(),
            CampaignsError::NotFound
        );
    }
    assert!(list(&fx, admin(2), json!({})).await.is_empty());
    let state: String = sqlx::query_scalar("SELECT state FROM graph.entity WHERE id = $1")
        .bind(c.id.as_uuid())
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(state, "deleted");
    // The slug is free again.
    let again = fx.draft(&member(1), "Short lived").await;
    assert_eq!(again.slug, "short-lived");
}

#[tokio::test]
async fn the_kill_switch_turns_every_call_into_service_unavailable() {
    let fx = Fx::new().await;
    let c = fx.draft(&member(1), "Switched").await;
    fx.gate(false).await;
    let cx = fx.cx(member(1));
    assert_eq!(
        fx.service
            .create(&cx, create(json!({"name": "x"})))
            .await
            .unwrap_err(),
        CampaignsError::Disabled
    );
    assert_eq!(
        fx.service.campaign(&cx, &c.key).await.unwrap_err(),
        CampaignsError::Disabled
    );
    assert_eq!(
        fx.service
            .update(&cx, &c.key, patch(json!({})), None)
            .await
            .unwrap_err(),
        CampaignsError::Disabled
    );
    assert_eq!(
        fx.service
            .act(
                &cx,
                &c.key,
                wrapt_campaigns_api::LifecycleCommand::Plan,
                None
            )
            .await
            .unwrap_err(),
        CampaignsError::Disabled
    );
    assert_eq!(
        fx.service
            .delete(&fx.cx(admin(2)), &c.key, None)
            .await
            .unwrap_err(),
        CampaignsError::Disabled
    );
    let listed = wrapt_campaigns::list(fx.deps.clone(), &cx, QueryRequest::default()).await;
    assert!(listed.is_err());
    fx.gate(true).await;
    assert!(fx.service.campaign(&cx, &c.key).await.is_ok());
}

fn big_doc(bytes: usize, fill: char) -> serde_json::Value {
    let text: String = std::iter::repeat_n(fill, bytes).collect();
    json!({"type": "doc", "content": [{"type": "paragraph", "content": [{"type": "text", "text": text}]}]})
}

#[tokio::test]
async fn a_description_update_emits_a_bounded_event_whatever_the_document_size() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let c = fx.draft(&member(1), "Long description").await;
    let first = big_doc(40_000, 'a');
    let second = big_doc(40_000, 'b');
    let a = fx
        .service
        .update(&cx, &c.key, patch(json!({"description": first})), None)
        .await
        .unwrap()
        .applied()
        .unwrap();
    let b = fx
        .service
        .update(
            &cx,
            &c.key,
            patch(json!({"description": second})),
            version(&a),
        )
        .await
        .unwrap()
        .applied()
        .unwrap();
    assert_eq!(b.description, Some(second));
    let events = fx.events("campaigns.campaign.updated").await;
    assert_eq!(events.len(), 2);
    for e in &events {
        let payload: serde_json::Value = e.get("payload");
        assert!(
            payload.to_string().len() < 2_000,
            "the event holds no document"
        );
        assert_eq!(payload["description_changed"], true);
        assert!(payload["description_bytes_after"].as_u64().unwrap() > 40_000);
    }
    // A document above the event limit can still be replaced and cleared.
    let huge = fx
        .service
        .update(
            &cx,
            &c.key,
            patch(json!({"description": big_doc(70_000, 'c')})),
            version(&b),
        )
        .await
        .unwrap()
        .applied()
        .unwrap();
    let cleared = fx
        .service
        .update(
            &cx,
            &c.key,
            patch(json!({"description": null})),
            version(&huge),
        )
        .await
        .unwrap()
        .applied()
        .unwrap();
    assert!(cleared.description.is_none());
    assert_eq!(fx.event_count("campaigns.campaign.updated").await, 4);
}
