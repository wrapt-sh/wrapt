//! Authorization of every admin method (plan D12): members, guests and agents are refused;
//! step-up is required where the plan marks it.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::{World, builder};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_privacy::{Privacy, PrivacyAdminError};
use wrapt_privacy_api::{Phase, RequestType};

type Call = for<'a> fn(
    &'a Privacy,
    &'a Ctx,
    &'a Fixture,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<(), PrivacyAdminError>> + 'a>,
>;

struct Fixture {
    request: Uuid,
    hold: Uuid,
    entity_ref: String,
    intake: wrapt_privacy_api::Intake,
}

macro_rules! c {
    ($name:literal, $step:literal, |$p:ident, $cx:ident, $f:ident| $body:expr) => {
        (
            $name,
            (|$p, $cx, $f| Box::pin(async move { $body.map(|_| ()) })) as Call,
            $step,
        )
    };
}

/// (name, call, needs step-up)
fn calls() -> Vec<(&'static str, Call, bool)> {
    vec![
        c!("intake", false, |p, cx, f| p
            .intake(cx, f.intake.clone())
            .await),
        c!("get", false, |p, cx, f| p.get(cx, f.request).await),
        c!("list", false, |p, cx, _f| p
            .list(cx, Default::default(), None, 5)
            .await),
        c!("reject", false, |p, cx, f| p
            .reject(cx, f.request, "no")
            .await),
        c!("close", false, |p, cx, f| p
            .close(cx, f.request, "done")
            .await),
        c!("verify", true, |p, cx, f| p.verify(cx, f.request).await),
        c!("retry", true, |p, cx, f| p.retry(cx, f.request).await),
        c!("export", true, |p, cx, f| p.export(cx, f.request).await),
        c!("retention", false, |p, cx, _f| p.retention(cx).await),
        c!("set_override", true, |p, cx, _f| p
            .set_override(cx, "alpha.logs", 5, "r")
            .await),
        c!("clear_override", true, |p, cx, _f| p
            .clear_override(cx, "alpha.logs")
            .await),
        c!("place_hold", true, |p, cx, f| p
            .place_hold(cx, &f.entity_ref, "r")
            .await),
        c!("release_hold", true, |p, cx, f| p
            .release_hold(cx, f.hold, "r")
            .await),
        c!("holds", false, |p, cx, _f| p.holds(cx).await),
        c!("sweeps", false, |p, cx, _f| p.sweeps(cx, 5).await),
        c!("ropa", false, |p, cx, _f| std::future::ready(p.ropa(cx))
            .await),
    ]
}

async fn fixture(w: &World) -> Fixture {
    let request = w.open(RequestType::Access).await;
    let (_, entity_ref) = w.entity().await;
    let hold = w
        .privacy
        .place_hold(&w.admin(), &entity_ref.to_string(), "seed")
        .await
        .unwrap();
    let (_, other) = w.entity().await;
    Fixture {
        request: request.id,
        hold: hold.id,
        entity_ref: other.to_string(),
        intake: w.intake(RequestType::Access),
    }
}

#[tokio::test]
async fn members_guests_and_agents_are_refused_everywhere() {
    let (b, _) = builder().module("alpha", Phase::Source);
    let w = b
        .rule("alpha", support::sweeper_rule("alpha.logs", 30))
        .build()
        .await;
    let f = fixture(&w).await;
    for (name, call, _) in calls() {
        for (who, cx) in [
            ("member", w.member()),
            ("guest", w.guest()),
            ("agent", w.agent()),
        ] {
            let result = call(&w.privacy, &cx, &f).await;
            assert_eq!(result, Err(PrivacyAdminError::Forbidden), "{name} as {who}");
        }
    }
}

#[tokio::test]
async fn step_up_is_enforced_exactly_where_the_plan_marks_it() {
    let (b, _) = builder().module("alpha", Phase::Source);
    let w = b
        .rule("alpha", support::sweeper_rule("alpha.logs", 30))
        .build()
        .await;
    let f = fixture(&w).await;
    for (name, call, step_up) in calls() {
        for (who, cx) in [("stale session", w.admin_stale()), ("PAT", w.pat())] {
            let result = call(&w.privacy, &cx, &f).await;
            if step_up {
                assert_eq!(
                    result,
                    Err(PrivacyAdminError::StepUpRequired),
                    "{name} as {who}"
                );
            } else {
                assert_ne!(
                    result,
                    Err(PrivacyAdminError::StepUpRequired),
                    "{name} as {who}"
                );
                assert_ne!(result, Err(PrivacyAdminError::Forbidden), "{name} as {who}");
            }
        }
    }
}
