//! The subscription authorizer over the graph (KR8 plan T10, D10). Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use support::{World, member, restricted, scoped_token, user_id, world};
use uuid::Uuid;
use wrapt_core::principal::{DataClass, Principal};
use wrapt_core::refs::HumanKey;
use wrapt_core::time::Clock;
use wrapt_graph::{Acl, AliasReason, NewChild, Visibility};
use wrapt_realtime::Topic;
use wrapt_realtime::authorize::{
    AuthorizeMode, AuthzError, Decision, GraphAuthorizer, SubscriptionAuthorizer,
};
use wrapt_realtime::protocol::ErrorCode;
use wrapt_testkit::manual_clock;

fn authorizer(w: &World) -> GraphAuthorizer {
    let clock: Arc<dyn Clock> = manual_clock();
    GraphAuthorizer::new(
        w.db().clone(),
        w.graph.clone(),
        Arc::clone(&w.registry),
        clock,
    )
}

async fn decide(a: &GraphAuthorizer, p: &Principal, topics: &[&str]) -> Vec<Decision> {
    decide_in(a, p, topics, AuthorizeMode::Subscribe).await
}

async fn decide_in(
    a: &GraphAuthorizer,
    p: &Principal,
    topics: &[&str],
    mode: AuthorizeMode,
) -> Vec<Decision> {
    let batch: Vec<(String, Topic)> = topics
        .iter()
        .enumerate()
        .map(|(i, t)| (format!("s{i}"), Topic::parse(t).unwrap()))
        .collect();
    a.authorize(p, &batch, mode).await.unwrap()
}

fn reject(code: ErrorCode) -> Decision {
    Decision::Reject {
        code,
        message: None,
    }
}

fn code_of(d: &Decision) -> Option<ErrorCode> {
    match d {
        Decision::Allow | Decision::AllowAs(_) => None,
        Decision::Reject { code, .. } => Some(*code),
    }
}

#[tokio::test]
async fn active_and_archived_entities_are_allowed() {
    let w = world().await;
    let a = authorizer(&w);
    let (_, k1) = w.widget("One").await;
    let (id2, k2) = w.widget("Two").await;
    let mut tx = w.widgets_tx().await;
    w.graph.archive(&mut tx, id2).await.unwrap();
    tx.commit().await.unwrap();
    let got = decide(
        &a,
        &member("bob"),
        &[&format!("entity:{k1}"), &format!("entity:{k2}")],
    )
    .await;
    assert_eq!(got, vec![Decision::Allow, Decision::Allow]);
}

#[tokio::test]
async fn restricted_deleted_unknown_and_classed_entities_are_forbidden() {
    let w = world().await;
    let a = authorizer(&w);
    let (_, hidden) = w
        .widget_with("Hidden", restricted(&[user_id("alice").as_uuid()]))
        .await;
    let (gone, deleted) = w.widget("Gone").await;
    let (_, classed) = w
        .widget_with(
            "Classed",
            Acl {
                visibility: Visibility::Org,
                principals: vec![],
                data_class: Some(DataClass::Revenue),
            },
        )
        .await;
    let mut tx = w.widgets_tx().await;
    w.graph.delete(&mut tx, gone).await.unwrap();
    tx.commit().await.unwrap();
    let topics = [
        format!("entity:{hidden}"),
        format!("entity:{deleted}"),
        "entity:ZZ-9".to_owned(),
        format!("entity:{classed}"),
        format!("links:{hidden}"),
        format!("activity:{hidden}"),
    ];
    let refs: Vec<&str> = topics.iter().map(String::as_str).collect();
    let got = decide(&a, &member("bob"), &refs).await;
    assert!(
        got.iter().all(|d| code_of(d) == Some(ErrorCode::Forbidden)),
        "{got:?}"
    );
    // the listed user sees the restricted one
    let got = decide(&a, &member("alice"), &[&format!("entity:{hidden}")]).await;
    assert_eq!(got, vec![Decision::Allow]);
}

#[tokio::test]
async fn anchored_refs_are_invalid_without_a_lookup() {
    let w = world().await;
    let a = authorizer(&w);
    let (_, k) = w.widget("One").await;
    let got = decide(
        &a,
        &member("bob"),
        &[
            &format!("entity:{k}#section"),
            &format!("links:{k}#x"),
            &format!("activity:{k}#x"),
        ],
    )
    .await;
    assert!(
        got.iter()
            .all(|d| code_of(d) == Some(ErrorCode::InvalidTopic))
    );
    assert_eq!(
        a.resolve_calls(),
        0,
        "no lookup for a ref that cannot match"
    );
}

#[tokio::test]
async fn aliases_and_merged_losers_name_the_canonical_ref() {
    let w = world().await;
    let a = authorizer(&w);
    let (winner, wk) = w.widget("Winner").await;
    let (loser, lk) = w.widget("Loser").await;
    let mut tx = w.widgets_tx().await;
    w.graph.merge(&mut tx, loser, winner).await.unwrap();
    tx.commit().await.unwrap();
    let got = decide(
        &a,
        &member("bob"),
        &[&format!("entity:{lk}"), &format!("entity:{wk}")],
    )
    .await;
    match &got[0] {
        Decision::Reject {
            code: ErrorCode::InvalidTopic,
            message: Some(m),
        } => assert!(m.contains(&wk.to_string()), "names the canonical ref: {m}"),
        other => panic!("expected invalid_topic naming {wk}, got {other:?}"),
    }
    assert_eq!(got[1], Decision::Allow);

    // a re-authorization keeps a ref that became a merged loser
    let kept = decide_in(
        &a,
        &member("bob"),
        &[&format!("entity:{lk}")],
        AuthorizeMode::Reauthorize,
    )
    .await;
    assert_eq!(kept, vec![Decision::Allow]);
}

#[tokio::test]
async fn an_alias_ref_is_invalid_topic() {
    let w = world().await;
    let a = authorizer(&w);
    let (id, k) = w.widget("One").await;
    let mut tx = w.widgets_tx().await;
    w.graph
        .add_alias(
            &mut tx,
            "OLD-5".parse::<HumanKey>().unwrap(),
            id,
            AliasReason::Imported,
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let got = decide(&a, &member("bob"), &["entity:OLD-5"]).await;
    match &got[0] {
        Decision::Reject {
            code: ErrorCode::InvalidTopic,
            message: Some(m),
        } => assert!(m.contains(&k.to_string()), "{m}"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_canonical_child_ref_is_accepted() {
    let w = world().await;
    let a = authorizer(&w);
    let (parent, parent_key) = w.widget("Parent").await;
    let mut tx = w.widgets_tx().await;
    let (_, child) = w
        .graph
        .register_child(
            &mut tx,
            NewChild {
                id: Uuid::now_v7(),
                parent,
                kind: "part".into(),
                title: "Part".into(),
                chip_state: None,
                acl: Acl::org(),
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let got = decide(
        &a,
        &member("bob"),
        &[&format!("entity:{parent_key}/{child}")],
    )
    .await;
    assert_eq!(got, vec![Decision::Allow]);
}

#[tokio::test]
async fn collections_depend_on_registration_and_module_scope() {
    let w = world().await;
    let a = authorizer(&w);
    let topics = [
        "collection:widgets",
        "collection:tasks",
        "collection:gadgets",
    ];
    let got = decide(&a, &member("bob"), &topics).await;
    assert_eq!(
        got.iter().map(code_of).collect::<Vec<_>>(),
        vec![None, Some(ErrorCode::InvalidTopic), None]
    );
    let got = decide(&a, &scoped_token("bob"), &topics).await;
    assert_eq!(
        got.iter().map(code_of).collect::<Vec<_>>(),
        vec![
            Some(ErrorCode::Forbidden),
            Some(ErrorCode::InvalidTopic),
            Some(ErrorCode::Forbidden)
        ]
    );
    assert_eq!(a.resolve_calls(), 0, "collections need no lookup");
}

#[tokio::test]
async fn user_activity_home_and_unsupported_topics() {
    let w = world().await;
    let a = authorizer(&w);
    let got = decide(
        &a,
        &scoped_token("bob"),
        &[
            "user:me",
            "activity:home",
            "presence:WG-1",
            "channel:thread:TH-1/output",
        ],
    )
    .await;
    assert_eq!(
        got.iter().map(code_of).collect::<Vec<_>>(),
        vec![
            None,
            None,
            Some(ErrorCode::Unsupported),
            Some(ErrorCode::Unsupported)
        ]
    );
    assert_eq!(a.resolve_calls(), 0);
}

#[tokio::test]
async fn thirty_refs_are_resolved_in_one_call() {
    let w = world().await;
    let a = authorizer(&w);
    let mut topics = Vec::new();
    for i in 0..30 {
        let (_, k) = w.widget(&format!("W{i}")).await;
        topics.push(format!("entity:{k}"));
    }
    topics.push(topics[0].clone());
    topics.push("links:WG-1".to_owned());
    let refs: Vec<&str> = topics.iter().map(String::as_str).collect();
    let got = decide(&a, &member("bob"), &refs).await;
    assert!(got.iter().all(|d| *d == Decision::Allow));
    assert_eq!(a.resolve_calls(), 1);
}

#[tokio::test]
async fn a_closed_pool_is_a_transient_error() {
    let w = world().await;
    let a = authorizer(&w);
    w.db().pool().close().await;
    let batch = vec![("s".to_owned(), Topic::parse("entity:WG-1").unwrap())];
    let err = a
        .authorize(&member("bob"), &batch, AuthorizeMode::Subscribe)
        .await
        .unwrap_err();
    assert!(matches!(err, AuthzError::Unavailable(_)), "{err:?}");
    let _ = reject(ErrorCode::Forbidden);
}

#[derive(Debug)]
struct OneProject(Uuid);

impl wrapt_realtime::ProjectTopics for OneProject {
    fn find<'a>(
        &'a self,
        key: &'a str,
    ) -> futures_util::future::BoxFuture<'a, Result<Option<Uuid>, AuthzError>> {
        Box::pin(
            async move { Ok((key == "halcyon" || key == self.0.to_string()).then_some(self.0)) },
        )
    }
}

#[tokio::test]
async fn the_project_topic_follows_project_membership_and_is_refused_without_a_registry() {
    use wrapt_core::principal::ProjectSet;
    let w = world().await;
    let project = Uuid::from_u128(0xa1);
    let a = authorizer(&w).with_projects(Arc::new(OneProject(project)));
    let canonical = Decision::AllowAs(Topic::Project(project.hyphenated().to_string()));
    let topics = ["project:halcyon", "project:orion"];
    let who = |projects| member("bob").with_projects(projects);
    for (principal, first) in [
        (who(ProjectSet::list([project])), canonical.clone()),
        (who(ProjectSet::All), canonical.clone()),
        (who(ProjectSet::Unscoped), canonical.clone()),
        (Principal::system(), canonical.clone()),
        (
            who(ProjectSet::list([Uuid::from_u128(0xb2)])),
            reject(ErrorCode::InvalidTopic),
        ),
        (who(ProjectSet::list([])), reject(ErrorCode::InvalidTopic)),
    ] {
        let got = decide(&a, &principal, &topics).await;
        // an unknown project is refused the same way as one the caller cannot reach
        assert_eq!(
            got,
            vec![first, reject(ErrorCode::InvalidTopic)],
            "{principal:?}"
        );
    }
    // a re-authorization of the stored (canonical) topic follows the new principal
    let stored = format!("project:{}", project.hyphenated());
    let kept = decide_in(
        &a,
        &who(ProjectSet::list([project])),
        &[&stored],
        AuthorizeMode::Reauthorize,
    )
    .await;
    assert_eq!(kept, vec![canonical]);
    let lost = decide_in(
        &a,
        &who(ProjectSet::list([])),
        &[&stored],
        AuthorizeMode::Reauthorize,
    )
    .await;
    assert_eq!(lost, vec![reject(ErrorCode::InvalidTopic)]);
    // no registry wired: refused like an unknown topic
    let bare = authorizer(&w);
    assert_eq!(
        decide(&bare, &who(ProjectSet::All), &["project:halcyon"]).await,
        vec![reject(ErrorCode::InvalidTopic)]
    );
}
