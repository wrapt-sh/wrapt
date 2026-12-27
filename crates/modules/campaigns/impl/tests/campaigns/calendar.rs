//! The campaign calendar (CM7a group B): the range rule, markers and pins that also put a
//! campaign in range, the four readout windows, filters, undated campaigns, visibility and the
//! limits.

use serde_json::{Value, json};
use wrapt_campaigns_api::{
    CampaignCalendar, CampaignCalendarItem, CampaignRangeQuery, CampaignsError,
};

use crate::support::{Fx, cmd, create, guest, member, user};

fn range(v: Value) -> CampaignRangeQuery {
    cmd(v)
}

/// A draft with a name, a type and dates (`null` for none).
async fn dated(fx: &Fx, owner: u128, name: &str, kind: &str, start: Value, end: Value) -> String {
    fx.service
        .create(
            &fx.cx(member(owner)),
            create(json!({"name": name, "type": kind, "start": start, "end": end})),
        )
        .await
        .unwrap()
        .key
}

async fn set(fx: &Fx, key: &str, assignments: &str) {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE campaigns.campaign SET {assignments} WHERE number = $1"
    )))
    .bind(key.trim_start_matches("MC-").parse::<i64>().unwrap())
    .execute(fx.test.admin())
    .await
    .unwrap();
}

async fn calendar(fx: &Fx, who: u128, q: Value) -> CampaignCalendar {
    fx.service
        .calendar(&fx.cx(member(who)), range(q))
        .await
        .unwrap()
}

fn keys(c: &CampaignCalendar) -> Vec<&str> {
    c.items.iter().map(|i| i.key.as_str()).collect()
}

fn item<'a>(c: &'a CampaignCalendar, key: &str) -> &'a CampaignCalendarItem {
    c.items.iter().find(|i| i.key == key).unwrap()
}

fn markers(i: &CampaignCalendarItem) -> Vec<(String, String, Option<String>)> {
    i.markers
        .iter()
        .map(|m| {
            (
                serde_json::to_value(m.kind)
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .to_owned(),
                m.date.to_string(),
                m.window.clone(),
            )
        })
        .collect()
}

fn m(kind: &str, date: &str, window: Option<&str>) -> (String, String, Option<String>) {
    (kind.to_owned(), date.to_owned(), window.map(str::to_owned))
}

#[tokio::test]
async fn a_bar_is_in_range_when_it_intersects_it_and_the_items_are_ordered() {
    let fx = Fx::new().await;
    let inside = dated(
        &fx,
        1,
        "Inside",
        "webinar",
        json!("2026-11-10"),
        json!("2026-11-20"),
    )
    .await;
    let always_on = dated(
        &fx,
        1,
        "Always on",
        "content",
        json!("2026-10-01"),
        Value::Null,
    )
    .await;
    let before = dated(
        &fx,
        1,
        "Before",
        "event",
        json!("2026-06-01"),
        json!("2026-06-30"),
    )
    .await;
    let after = dated(&fx, 1, "After", "event", json!("2026-12-05"), Value::Null).await;
    let on_the_edge = dated(
        &fx,
        1,
        "Edge",
        "pr",
        json!("2026-11-30"),
        json!("2026-12-10"),
    )
    .await;
    let c = calendar(&fx, 2, json!({"from": "2026-11-01", "to": "2026-11-30"})).await;
    assert_eq!(keys(&c), [always_on.as_str(), &inside, &on_the_edge]);
    assert!(!keys(&c).contains(&before.as_str()) && !keys(&c).contains(&after.as_str()));
    assert_eq!(
        (c.from.to_string(), c.to.to_string()),
        ("2026-11-01".into(), "2026-11-30".into())
    );
    assert_eq!(c.today.to_string(), "2026-10-20");
    let a = item(&c, &always_on);
    assert!(a.end.is_none() && a.start.unwrap().to_string() == "2026-10-01");
    assert_eq!(a.owner.id, user(1));
    assert_eq!(a.name, "Always on");
}

#[tokio::test]
async fn markers_cover_the_launch_the_stop_four_readout_windows_and_the_goal_due_date() {
    let fx = Fx::new().await;
    let owner = member(1);
    let c = fx.planned(&owner, "Markers").await; // 2026-11-01 to 2026-11-30, goal due 2026-12-15
    set(
        &fx,
        &c.key,
        "status = 'live', launched_at = '2026-11-02T09:00:00Z'",
    )
    .await;
    let cal = calendar(&fx, 1, json!({"from": "2026-11-01", "to": "2026-12-31"})).await;
    let i = item(&cal, &c.key);
    assert_eq!(
        markers(i),
        [
            m("launch", "2026-11-02", None),
            m("stop", "2026-11-30", None),
            m("readout", "2026-12-02", Some("launch_30")),
            m("goal_due", "2026-12-15", None),
        ],
        "launch_90 (2027-01-31) is outside the range and not returned"
    );
    // Stopped: the stop windows count from the stop, all four windows are markers.
    set(
        &fx,
        &c.key,
        "status = 'stopped', stopped_at = '2026-11-05T09:00:00Z'",
    )
    .await;
    let cal = calendar(&fx, 1, json!({"from": "2026-11-01", "to": "2027-03-01"})).await;
    assert_eq!(
        markers(item(&cal, &c.key)),
        [
            m("launch", "2026-11-02", None),
            m("stop", "2026-11-05", None),
            m("readout", "2026-12-02", Some("launch_30")),
            m("readout", "2026-12-05", Some("stop_30")),
            m("goal_due", "2026-12-15", None),
            m("readout", "2027-01-31", Some("launch_90")),
            m("readout", "2027-02-03", Some("stop_90")),
        ]
    );
}

#[tokio::test]
async fn a_campaign_that_ended_before_the_range_shows_when_a_readout_marker_falls_inside() {
    let fx = Fx::new().await;
    let c = fx.planned(&member(1), "Ended").await;
    set(
        &fx,
        &c.key,
        "status = 'stopped', launched_at = '2026-11-02T09:00:00Z', stopped_at = '2026-11-05T09:00:00Z'",
    )
    .await;
    // The bar (2026-11-01 to 2026-11-30) is long over; the stop+30 readout is due 2026-12-05.
    let cal = calendar(&fx, 1, json!({"from": "2026-12-04", "to": "2026-12-06"})).await;
    assert_eq!(keys(&cal), [c.key.as_str()]);
    assert_eq!(
        markers(item(&cal, &c.key)),
        [m("readout", "2026-12-05", Some("stop_30"))],
        "only what is inside the range"
    );
    let none = calendar(&fx, 1, json!({"from": "2027-03-01", "to": "2027-03-31"})).await;
    assert!(none.items.is_empty());
}

#[tokio::test]
async fn partner_pins_put_a_campaign_in_range_and_are_returned_only_inside_it() {
    let fx = Fx::new().await;
    fx.people.person("P-1", "Maya Fictional");
    fx.keys.person("P-1");
    let c = dated(
        &fx,
        1,
        "Partners",
        "partnership",
        json!("2026-06-01"),
        json!("2026-06-30"),
    )
    .await;
    let cx = fx.cx(member(1));
    let p = fx
        .partners
        .create_partner(
            &cx,
            &c,
            cmd(json!({"person_key": "P-1", "outlet": "Fictional Blog"})),
        )
        .await
        .unwrap();
    fx.partners
        .record_access(
            &cx,
            &c,
            p.id,
            cmd(json!({"kind": "trial", "length_days": 14, "workspace": "maya-trial", "granted_at": "2026-11-02"})),
            None,
        )
        .await
        .unwrap();
    let p = fx.partners.partner(&cx, &c, p.id).await.unwrap();
    fx.partners
        .update_partner(
            &cx,
            &c,
            p.partner.id,
            cmd(json!({"deliverables": [{"kind": "review", "title": "Product review", "status": "published",
                "url": "https://blog.example/review", "published_on": "2026-11-10"}]})),
            Some(p.partner.version),
        )
        .await
        .unwrap();
    let pins = |cal: &CampaignCalendar| -> Vec<(String, String)> {
        item(cal, &c)
            .pins
            .iter()
            .map(|p| {
                assert_eq!(p.partner_key, p.partner_key.trim());
                (
                    serde_json::to_value(p.kind)
                        .unwrap()
                        .as_str()
                        .unwrap()
                        .to_owned(),
                    p.date.to_string(),
                )
            })
            .collect()
    };
    let cal = calendar(&fx, 2, json!({"from": "2026-11-10", "to": "2026-11-20"})).await;
    assert_eq!(
        pins(&cal),
        [
            ("published".into(), "2026-11-10".into()),
            ("access_expiry".into(), "2026-11-16".into())
        ],
        "the access start (11-02) is outside the range; the bar ended in June"
    );
    let all = calendar(&fx, 2, json!({"from": "2026-11-01", "to": "2026-11-30"})).await;
    assert_eq!(
        pins(&all),
        [
            ("access_start".into(), "2026-11-02".into()),
            ("published".into(), "2026-11-10".into()),
            ("access_expiry".into(), "2026-11-16".into()),
        ]
    );
    assert!(
        item(&all, &c)
            .pins
            .iter()
            .all(|p| p.partner_key == p_id(&all, &c))
    );
    let elsewhere = calendar(&fx, 2, json!({"from": "2027-01-01", "to": "2027-01-31"})).await;
    assert!(elsewhere.items.is_empty());
}

fn p_id(cal: &CampaignCalendar, key: &str) -> String {
    item(cal, key).pins[0].partner_key.clone()
}

#[tokio::test]
async fn filters_narrow_by_type_status_and_owner_and_undated_campaigns_are_counted() {
    let fx = Fx::new().await;
    let a = dated(
        &fx,
        1,
        "A",
        "webinar",
        json!("2026-11-10"),
        json!("2026-11-12"),
    )
    .await;
    let b = dated(
        &fx,
        2,
        "B",
        "event",
        json!("2026-11-10"),
        json!("2026-11-12"),
    )
    .await;
    set(&fx, &b, "status = 'planned'").await;
    let _undated = dated(&fx, 1, "Undated", "webinar", Value::Null, Value::Null).await;
    let _undated_event = dated(&fx, 2, "Undated event", "event", Value::Null, Value::Null).await;
    let q = |extra: Value| {
        let mut base = json!({"from": "2026-11-01", "to": "2026-11-30"});
        base.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        base
    };
    let all = calendar(&fx, 3, q(json!({}))).await;
    assert_eq!(keys(&all), [a.as_str(), &b]);
    assert_eq!(all.undated, 2);
    let t = calendar(&fx, 3, q(json!({"types": ["event"]}))).await;
    assert_eq!((keys(&t), t.undated), (vec![b.as_str()], 1));
    let s = calendar(&fx, 3, q(json!({"statuses": ["draft"]}))).await;
    assert_eq!(keys(&s), [a.as_str()]);
    let o = calendar(&fx, 3, q(json!({"owners": [user(2)]}))).await;
    assert_eq!(keys(&o), [b.as_str()]);
    let both = calendar(
        &fx,
        3,
        q(json!({"types": ["event", "webinar"], "owners": [user(1)]})),
    )
    .await;
    assert_eq!(keys(&both), [a.as_str()]);
}

#[tokio::test]
async fn a_restricted_campaign_is_absent_for_a_non_member_and_not_counted_undated() {
    let fx = Fx::new().await;
    let secret = fx
        .service
        .create(
            &fx.cx(member(1)),
            create(json!({"name": "Secret", "visibility": "restricted", "start": "2026-11-10"})),
        )
        .await
        .unwrap();
    let hidden_undated = fx
        .service
        .create(
            &fx.cx(member(1)),
            create(json!({"name": "Secret undated", "visibility": "restricted"})),
        )
        .await
        .unwrap();
    let q = json!({"from": "2026-11-01", "to": "2026-11-30"});
    let own = calendar(&fx, 1, q.clone()).await;
    assert_eq!((keys(&own), own.undated), (vec![secret.key.as_str()], 1));
    let other = calendar(&fx, 2, q.clone()).await;
    assert!(other.items.is_empty());
    assert_eq!(other.undated, 0, "{}", hidden_undated.key);
    let guest = fx.service.calendar(&fx.cx(guest(3)), range(q)).await;
    assert!(guest.map_or(true, |c| c.items.is_empty()));
}

#[tokio::test]
async fn the_range_is_required_ordered_and_bounded() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    for bad in [
        json!({}),
        json!({"from": "2026-11-01"}),
        json!({"to": "2026-11-30"}),
        json!({"from": "2026-11-30", "to": "2026-11-01"}),
        // 801 days apart.
        json!({"from": "2026-01-01", "to": "2028-03-12"}),
    ] {
        let e = fx
            .service
            .calendar(&cx, range(bad.clone()))
            .await
            .unwrap_err();
        assert!(matches!(e, CampaignsError::Invalid(_)), "{bad}: {e:?}");
    }
    // 800 days apart is the most that is allowed.
    assert!(
        fx.service
            .calendar(
                &cx,
                range(json!({"from": "2026-01-01", "to": "2028-03-11"}))
            )
            .await
            .is_ok()
    );
    // The same day is a range of one day.
    assert!(
        fx.service
            .calendar(
                &cx,
                range(json!({"from": "2026-11-01", "to": "2026-11-01"}))
            )
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn more_than_five_hundred_items_ask_for_a_narrower_range() {
    let fx = Fx::new().await;
    let first = dated(&fx, 1, "First", "webinar", json!("2026-11-10"), Value::Null).await;
    sqlx::query(
        "INSERT INTO campaigns.campaign (id, number, slug, name, type, owner_id, start_date, created_at, created_by, created_via, updated_at, updated_by, updated_via, project_id) \
         SELECT gen_random_uuid(), 1000 + g, 'bulk-' || g, 'Bulk ' || g, 'webinar', owner_id, DATE '2026-11-11', created_at, created_by, created_via, updated_at, updated_by, updated_via, project_id \
         FROM campaigns.campaign, generate_series(1, 500) g WHERE number = $1",
    )
    .bind(first.trim_start_matches("MC-").parse::<i64>().unwrap())
    .execute(fx.test.admin())
    .await
    .unwrap();
    let e = fx
        .service
        .calendar(
            &fx.cx(member(1)),
            range(json!({"from": "2026-11-01", "to": "2026-11-30"})),
        )
        .await
        .unwrap_err();
    assert!(matches!(e, CampaignsError::Invalid(_)), "{e:?}");
    let narrow = calendar(&fx, 1, json!({"from": "2026-11-10", "to": "2026-11-10"})).await;
    assert_eq!(narrow.items.len(), 1);
}

#[tokio::test]
async fn the_routes_read_repeated_filters_and_refuse_a_bad_query_with_a_problem() {
    use crate::support::http::Api;
    let api = Api::new().await;
    dated(
        &api.fx,
        1,
        "Event",
        "event",
        json!("2026-11-10"),
        json!("2026-11-12"),
    )
    .await;
    dated(
        &api.fx,
        1,
        "Webinar",
        "webinar",
        json!("2026-11-10"),
        json!("2026-11-12"),
    )
    .await;
    dated(
        &api.fx,
        1,
        "Pr",
        "pr",
        json!("2026-11-10"),
        json!("2026-11-12"),
    )
    .await;
    for (template, uri) in [
        (
            "/api/v1/campaigns/calendar",
            "/api/v1/campaigns/calendar?from=2026-11-01&to=2026-11-30&type=event&type=webinar&owner=%40me",
        ),
        (
            "/api/v1/campaigns/portfolio",
            "/api/v1/campaigns/portfolio?from=2026-11-01&to=2026-11-30&type=event&type=webinar&status=draft",
        ),
    ] {
        let r = api.get("tok-ann", template, uri).await;
        assert_eq!(r.status, 200, "{uri}: {}", r.body);
    }
    let r = api
        .get(
            "tok-ann",
            "/api/v1/campaigns/calendar",
            "/api/v1/campaigns/calendar?from=2026-11-01&to=2026-11-30&type=event&type=webinar",
        )
        .await;
    assert_eq!(r.body["items"].as_array().unwrap().len(), 2, "{}", r.body);
    assert_eq!(r.body["undated"], 0);
    for uri in [
        "/api/v1/campaigns/calendar",
        "/api/v1/campaigns/calendar?from=2026-11-01&to=2026-11-30&type=bogus",
        "/api/v1/campaigns/calendar?from=2026-11-01&to=2026-11-30&limit=5",
        "/api/v1/campaigns/calendar?from=2026-11-01&from=2026-11-02&to=2026-11-30",
        "/api/v1/campaigns/calendar?from=yesterday&to=2026-11-30",
    ] {
        let r = api.get("tok-ann", "/api/v1/campaigns/calendar", uri).await;
        assert_eq!(r.status, 422, "{uri}: {}", r.body);
    }
}
