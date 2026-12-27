//! Tracked links and the UTM builder (amendment A2).

use serde_json::json;
use sqlx::Row;
use wrapt_campaigns_api::{CampaignsError, LifecycleCommand as C, NewTrackedLink, UtmRequest};

use crate::support::{Fx, cmd, create, member, patch};

fn link(v: serde_json::Value) -> NewTrackedLink {
    cmd(v)
}

fn base(url: &str) -> serde_json::Value {
    json!({"destination_url": url, "utm_source": "LinkedIn", "utm_medium": "Social Ads", "channel": "LinkedIn"})
}

#[tokio::test]
async fn a_link_gets_a_code_that_is_its_utm_content_and_the_slug_is_its_campaign() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.draft(&owner, "Spring Webinar").await;
    let made = fx
        .service
        .add_link(
            &cx,
            &c.key,
            link(base(
                "https://example.com/landing?ref=news&utm_source=old#top",
            )),
        )
        .await
        .unwrap();
    let l = made.link;
    assert_eq!(l.code.len(), 8);
    assert_eq!(l.utm_content, l.code);
    assert_eq!(l.utm_campaign, c.slug);
    assert_eq!(
        (l.utm_source.as_str(), l.utm_medium.as_str()),
        ("linkedin", "social-ads")
    );
    assert_eq!(
        l.url,
        format!(
            "https://example.com/landing?ref=news&utm_source=linkedin&utm_medium=social-ads&utm_campaign={}&utm_content={}#top",
            c.slug, l.code
        )
    );
    assert!(!l.archived);
    assert_eq!(fx.service.links(&cx, &c.key).await.unwrap().len(), 1);
    assert_eq!(fx.event_count("campaigns.link.created").await, 1);
    let payload: serde_json::Value = fx.events("campaigns.link.created").await[0].get("payload");
    assert_eq!(payload["code"], l.code);
}

#[tokio::test]
async fn utm_content_is_never_an_input() {
    let err = serde_json::from_value::<NewTrackedLink>(json!({
        "destination_url": "https://example.com", "utm_source": "a", "utm_medium": "b", "utm_content": "mine"
    }));
    assert!(err.is_err());
}

#[tokio::test]
async fn the_host_allow_list_decides_and_an_empty_one_warns() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.draft(&owner, "Hosts").await;

    // No list: https only, with a warning.
    let open = fx
        .service
        .add_link(&cx, &c.key, link(base("https://anywhere.example/p")))
        .await
        .unwrap();
    assert_eq!(open.warnings, ["campaigns.link_hosts_unset"]);
    for bad in [
        "http://anywhere.example/",
        "ftp://anywhere.example/",
        "javascript:alert(1)",
    ] {
        let r = fx.service.add_link(&cx, &c.key, link(base(bad))).await;
        assert!(matches!(r, Err(CampaignsError::Invalid(_))), "{bad}");
    }

    // With a list: only matching hosts, no warning, subdomains by a leading dot.
    fx.setting(
        "campaigns.link_hosts",
        json!(["example.com", ".docs.example.org"]),
    )
    .await;
    let ok = fx
        .service
        .add_link(&cx, &c.key, link(base("http://a.docs.example.org/x")))
        .await
        .unwrap();
    assert!(ok.warnings.is_empty());
    for bad in [
        "https://evil.example/",
        "https://www.example.com/",
        "https://example.org/",
    ] {
        let r = fx.service.add_link(&cx, &c.key, link(base(bad))).await;
        let Err(CampaignsError::Invalid(e)) = r else {
            panic!("{bad}: {r:?}")
        };
        assert_eq!(e[0].pointer, "/destination_url");
    }
}

#[tokio::test]
async fn a_taken_code_is_refused_and_a_generated_collision_is_retried() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.draft(&owner, "Codes").await;
    let mut given = base("https://example.com/");
    given["code"] = json!("promo-1");
    let first = fx
        .service
        .add_link(&cx, &c.key, link(given.clone()))
        .await
        .unwrap();
    assert_eq!(first.link.code, "promo-1");
    assert_eq!(
        fx.service
            .add_link(&cx, &c.key, link(given))
            .await
            .unwrap_err(),
        CampaignsError::LinkCodeTaken
    );
    // The generator proposes the taken code twice before a free one.
    for code in ["promo-1", "promo-1", "fresh-code"] {
        fx.codes.push(code);
    }
    let made = fx
        .service
        .add_link(&cx, &c.key, link(base("https://example.com/")))
        .await
        .unwrap();
    assert_eq!(made.link.code, "fresh-code");
    let mut bad = base("https://example.com/");
    bad["code"] = json!("A!");
    assert!(matches!(
        fx.service.add_link(&cx, &c.key, link(bad)).await,
        Err(CampaignsError::Invalid(_))
    ));
}

#[tokio::test]
async fn archiving_keeps_the_row_emits_once_and_unknown_codes_are_not_found() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.draft(&owner, "Archive").await;
    let l = fx
        .service
        .add_link(&cx, &c.key, link(base("https://example.com/")))
        .await
        .unwrap()
        .link;
    let archived = fx.service.archive_link(&cx, &c.key, &l.code).await.unwrap();
    assert!(archived.archived);
    assert!(
        fx.service
            .archive_link(&cx, &c.key, &l.code)
            .await
            .unwrap()
            .archived
    );
    assert_eq!(fx.event_count("campaigns.link.archived").await, 1);
    assert_eq!(fx.service.links(&cx, &c.key).await.unwrap().len(), 1);
    assert_eq!(
        fx.service
            .archive_link(&cx, &c.key, "nope")
            .await
            .unwrap_err(),
        CampaignsError::NotFound
    );
    assert_eq!(
        fx.service
            .archive_link(&fx.cx(member(2)), &c.key, &l.code)
            .await
            .unwrap_err(),
        CampaignsError::Forbidden
    );
}

#[tokio::test]
async fn the_slug_is_locked_once_a_link_exists_even_an_archived_one() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.draft(&owner, "Slug lock").await;
    fx.service
        .update(&cx, &c.key, patch(json!({"slug": "renamed-before"})), None)
        .await
        .unwrap();
    let l = fx
        .service
        .add_link(&cx, &c.key, link(base("https://example.com/")))
        .await
        .unwrap()
        .link;
    assert_eq!(l.utm_campaign, "renamed-before");
    for _ in 0..2 {
        assert_eq!(
            fx.service
                .update(&cx, &c.key, patch(json!({"slug": "renamed-after"})), None)
                .await
                .unwrap_err(),
            CampaignsError::SlugLocked
        );
        fx.service.archive_link(&cx, &c.key, &l.code).await.unwrap();
    }
}

#[tokio::test]
async fn links_sent_with_create_are_created_with_the_campaign_and_satisfy_launch() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx
        .service
        .create(
            &cx,
            create(json!({
                "name": "With links", "start": "2026-11-01", "end": "2026-11-30", "channels": ["email"],
                "goal": {"metric_key": "MET-1", "target": 10.0, "due_date": "2026-12-01"},
                "links": [base("https://example.com/a"), base("https://example.com/b")]
            })),
        )
        .await
        .unwrap();
    let links = fx.service.links(&cx, &c.key).await.unwrap();
    assert_eq!(links.len(), 2);
    assert_ne!(links[0].code, links[1].code);
    assert_eq!(fx.event_count("campaigns.link.created").await, 2);
    // No not-trackable reason is needed: a tracked link exists.
    fx.service.act(&cx, &c.key, C::Plan, None).await.unwrap();
    assert!(fx.service.act(&cx, &c.key, C::Launch, None).await.is_ok());
    // A bad link rejects the whole create.
    let bad = fx
        .service
        .create(
            &cx,
            create(json!({"name": "Bad links", "links": [base("ftp://example.com/")]})),
        )
        .await;
    assert!(matches!(bad, Err(CampaignsError::Invalid(_))));
    let n: i64 =
        sqlx::query("SELECT count(*) AS n FROM campaigns.campaign WHERE name = 'Bad links'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap()
            .get("n");
    assert_eq!(n, 0);
}

#[tokio::test]
async fn the_stateless_builder_lowercases_encodes_and_keeps_other_query_parameters() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let r = fx
        .service
        .utm(
            &cx,
            cmd::<UtmRequest>(json!({
                "destination_url": "https://example.com/p?x=1&utm_medium=old", "slug": "spring-webinar",
                "source": "News Letter", "medium": "email", "term": "Dev Tools"
            })),
        )
        .await
        .unwrap();
    assert_eq!(
        r.url,
        "https://example.com/p?x=1&utm_source=news-letter&utm_medium=email&utm_campaign=spring-webinar&utm_term=dev-tools"
    );
    assert_eq!(r.params["utm_campaign"], "spring-webinar");
    assert_eq!(r.warnings, ["campaigns.link_hosts_unset"]);
    for body in [
        json!({"destination_url": "ftp://example.com", "slug": "abc", "source": "a", "medium": "b"}),
        json!({"destination_url": "https://example.com", "source": "a", "medium": "b"}),
        json!({"destination_url": "https://example.com", "slug": "abc", "source": " ", "medium": "b"}),
    ] {
        assert!(matches!(
            fx.service.utm(&cx, cmd::<UtmRequest>(body)).await,
            Err(CampaignsError::Invalid(_))
        ));
    }
}
