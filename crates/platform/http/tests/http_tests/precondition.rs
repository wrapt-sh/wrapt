//! T8: preconditions, ETags and the agent `If-Match` rule (plan D9).

#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::routing::{get, patch};
use rstest::rstest;
use serde_json::{Value, json};
use support::{body_bytes, body_json, core_ctx, send, wrapt};
use uuid::Uuid;
use wrapt_core::actor::{Actor, AgentInfo, AgentKind};
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::refs::Ref;
use wrapt_core::{Version, VersionConflict};
use wrapt_http::{
    ApiError, EntityTag, IfMatch, IfNoneMatch, ResponseResources, Versioned, precondition,
};

fn v(n: i64) -> Version {
    Version::try_from(n).unwrap()
}

fn router() -> Router {
    async fn show(if_none_match: IfNoneMatch) -> axum::response::Response {
        Versioned::new(v(13), json!({"key": "W-1", "title": "Brass hinge"}))
            .resource(Uuid::nil())
            .respond(&if_none_match)
    }
    async fn show_access(if_none_match: IfNoneMatch) -> axum::response::Response {
        Versioned::new(v(13), json!({"key": "W-1", "ref": "GD-1"}))
            .varies_with_access()
            .respond(&if_none_match)
    }
    // The body depends on who asks (`x-who`) and on that principal's access (`x-access`), as a
    // board's `my_role` or a task's related titles do; the version never changes.
    async fn show_reval(
        headers: axum::http::HeaderMap,
        if_none_match: IfNoneMatch,
    ) -> axum::response::Response {
        let get = |name: &str| {
            headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("-")
                .to_owned()
        };
        Versioned::new(
            v(13),
            json!({"key": "W-1", "who": get("x-who"), "role": get("x-access")}),
        )
        .varies_with_access()
        .revalidatable()
        .respond(&if_none_match)
    }
    async fn create() -> axum::response::Response {
        Versioned::new(v(1), json!({"key": "W-2"})).created("/api/v1/widgets/W-2")
    }
    async fn update(if_match: IfMatch) -> Result<axum::Json<Value>, ApiError> {
        let p = precondition(&if_match, None)?;
        Ok(axum::Json(
            json!({"expected": p.expected().map(Version::get)}),
        ))
    }
    async fn conflict() -> Result<(), ApiError> {
        Err(VersionConflict {
            expected: v(12),
            actual: v(13),
        }
        .into())
    }
    Router::new()
        .route("/w", get(show).patch(update))
        .route("/w-access", get(show_access))
        .route("/w-reval", get(show_reval).patch(update))
        .route("/w-new", axum::routing::post(create))
        .route("/w-conflict", patch(conflict))
}

async fn if_match(value: Option<&str>) -> (StatusCode, Value) {
    let h = wrapt(router());
    let mut b = Request::builder().method("PATCH").uri("/w");
    if let Some(value) = value {
        b = b.header(header::IF_MATCH, value);
    }
    let res = send(&h.app, b.body(Body::empty()).unwrap()).await;
    (res.status(), body_json(res).await)
}

#[tokio::test]
async fn if_match_parses_one_strong_tag_or_star() {
    let (status, body) = if_match(Some("\"12\"")).await;
    assert_eq!((status, &body["expected"]), (StatusCode::OK, &json!(12)));
    let (status, body) = if_match(Some("*")).await;
    assert_eq!((status, &body["expected"]), (StatusCode::OK, &Value::Null));
    let (status, body) = if_match(None).await;
    assert_eq!((status, &body["expected"]), (StatusCode::OK, &Value::Null));
}

#[rstest]
#[case("W/\"12\"")]
#[case("\"1\", \"2\"")]
#[case("\"x\"")]
#[case("12")]
#[case("\"0\"")]
#[case("\"-3\"")]
#[case("\"\"")]
#[case("")]
#[tokio::test]
async fn a_weak_tag_a_list_or_a_non_numeric_tag_is_malformed(#[case] value: &str) {
    let (status, body) = if_match(Some(value)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value:?}");
    assert_eq!(body["code"], "malformed_request", "{value:?}");
}

#[tokio::test]
async fn two_if_match_headers_are_malformed() {
    let h = wrapt(router());
    let req = Request::builder()
        .method("PATCH")
        .uri("/w")
        .header(header::IF_MATCH, "\"1\"")
        .header(header::IF_MATCH, "\"2\"")
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&h.app, req).await.status(), StatusCode::BAD_REQUEST);
}

#[test]
fn the_header_and_the_body_version_merge() {
    let header = IfMatch(Some(EntityTag::Version(v(12))));
    assert_eq!(precondition(&header, None).unwrap().expected(), Some(v(12)));
    assert_eq!(
        precondition(&header, Some(v(12))).unwrap().expected(),
        Some(v(12))
    );
    let err = precondition(&header, Some(v(13))).unwrap_err();
    assert_eq!(err.status(), 400);
    assert_eq!(err.problem().code, wrapt_core::ErrorCode::MalformedRequest);

    let none = IfMatch(None);
    assert_eq!(
        precondition(&none, Some(v(5))).unwrap().expected(),
        Some(v(5))
    );
    assert_eq!(precondition(&none, None).unwrap().expected(), None);

    let star = IfMatch(Some(EntityTag::Any));
    assert_eq!(precondition(&star, None).unwrap().expected(), None);
    assert_eq!(
        precondition(&star, Some(v(7))).unwrap().expected(),
        Some(v(7))
    );
}

fn agent_ctx() -> wrapt_core::Ctx {
    let actor = Actor::Agent {
        user_id: UserId::new(),
        agent: AgentInfo {
            kind: AgentKind::Thread,
            reference: "TH-1".parse::<Ref>().unwrap(),
            grant_id: GrantId::new(),
            provider: "claude_code".to_owned(),
        },
    };
    let principal = support::principal_of(&actor, wrapt_core::principal::PrincipalKind::Agent);
    wrapt_core::Ctx::builder(actor, principal, wrapt_testkit::manual_clock())
        .build()
        .unwrap()
}

#[test]
fn agents_must_name_a_specific_version() {
    let agent = agent_ctx();
    let none = precondition(&IfMatch(None), None).unwrap();
    let err = none.require_for(&agent).unwrap_err();
    assert_eq!(err.status(), 428);
    assert_eq!(
        err.problem().code,
        wrapt_core::ErrorCode::PreconditionRequired
    );

    let star = precondition(&IfMatch(Some(EntityTag::Any)), None).unwrap();
    assert_eq!(
        star.require_for(&agent).unwrap_err().status(),
        428,
        "* does not count"
    );

    let specific = precondition(&IfMatch(Some(EntityTag::Version(v(3)))), None).unwrap();
    assert!(specific.require_for(&agent).is_ok());
    let in_body = precondition(&IfMatch(None), Some(v(3))).unwrap();
    assert!(in_body.require_for(&agent).is_ok());
}

#[test]
fn an_agent_principal_without_its_grant_scope_still_needs_a_version() {
    // `Authenticated::actor` degrades such a principal to a user actor; the rule follows the
    // principal's kind, not the actor's.
    let user = UserId::new();
    let principal = wrapt_core::principal::Principal::new(
        user,
        wrapt_core::principal::Role::Member,
        wrapt_core::principal::PrincipalKind::Agent,
    );
    let cx = wrapt_core::Ctx::builder(
        Actor::User { user_id: user },
        principal,
        wrapt_testkit::manual_clock(),
    )
    .build()
    .unwrap();
    let none = precondition(&IfMatch(None), None).unwrap();
    assert_eq!(none.require_for(&cx).unwrap_err().status(), 428);
}

#[test]
fn people_may_omit_the_version() {
    let user = core_ctx();
    let none = precondition(&IfMatch(None), None).unwrap();
    assert!(none.require_for(&user).is_ok());
}

#[tokio::test]
async fn a_version_conflict_is_a_412_with_the_current_version() {
    let h = wrapt(router());
    let req = Request::builder()
        .method("PATCH")
        .uri("/w-conflict")
        .body(Body::empty())
        .unwrap();
    let res = send(&h.app, req).await;
    assert_eq!(res.status(), StatusCode::PRECONDITION_FAILED);
    let body = body_json(res).await;
    assert_eq!(body["code"], "version_conflict");
    assert_eq!(body["current_version"], 13);
}

async fn show(if_none_match: Option<&str>) -> axum::response::Response {
    let h = wrapt(router());
    let mut b = Request::builder().uri("/w");
    if let Some(value) = if_none_match {
        b = b.header(header::IF_NONE_MATCH, value);
    }
    send(&h.app, b.body(Body::empty()).unwrap()).await
}

#[tokio::test]
async fn versioned_responds_with_an_etag_and_the_body() {
    let res = show(None).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()[header::ETAG], "\"13\"");
    assert_eq!(
        res.extensions().get::<ResponseResources>(),
        Some(&ResponseResources(vec![Uuid::nil()]))
    );
    assert_eq!(res.headers()[header::CONTENT_TYPE], "application/json");
    assert_eq!(body_json(res).await["key"], "W-1");
}

#[rstest]
#[case("\"13\"")]
#[case("W/\"13\"")]
#[case("\"1\", \"13\"")]
#[case("*")]
#[case("\"12\", W/\"13\"")]
#[tokio::test]
async fn a_matching_if_none_match_is_a_304_without_a_body(#[case] value: &str) {
    let res = show(Some(value)).await;
    assert_eq!(res.status(), StatusCode::NOT_MODIFIED, "{value}");
    assert_eq!(res.headers()[header::ETAG], "\"13\"");
    assert!(body_bytes(res).await.is_empty());
}

#[rstest]
#[case("\"12\"")]
#[case("\"14\", \"15\"")]
#[case("\"x\"")]
#[case("13")]
#[tokio::test]
async fn a_different_if_none_match_is_a_200(#[case] value: &str) {
    let res = show(Some(value)).await;
    assert_eq!(res.status(), StatusCode::OK, "{value}");
    assert_eq!(res.headers()[header::ETAG], "\"13\"");
}

#[tokio::test]
async fn created_is_a_201_with_location_and_etag() {
    let h = wrapt(router());
    let req = Request::builder()
        .method("POST")
        .uri("/w-new")
        .body(Body::empty())
        .unwrap();
    let res = send(&h.app, req).await;
    assert_eq!(res.status(), StatusCode::CREATED);
    assert_eq!(res.headers()[header::LOCATION], "/api/v1/widgets/W-2");
    assert_eq!(res.headers()[header::ETAG], "\"1\"");
    assert_eq!(body_json(res).await["key"], "W-2");
}

#[tokio::test]
async fn a_body_that_varies_with_access_is_never_a_304() {
    let h = wrapt(router());
    let get = |uri: &'static str| {
        Request::builder()
            .uri(uri)
            .header(header::IF_NONE_MATCH, "\"13\"")
            .body(Body::empty())
            .unwrap()
    };
    let plain = send(&h.app, get("/w")).await;
    assert_eq!(plain.status(), StatusCode::NOT_MODIFIED);
    let etag = plain.headers()[header::ETAG].clone();
    let varying = send(&h.app, get("/w-access")).await;
    assert_eq!(varying.status(), StatusCode::OK);
    assert_eq!(varying.headers()[header::ETAG], etag);
    assert_eq!(body_json(varying).await["ref"], "GD-1");
}

async fn reval(who: &str, access: &str, inm: Option<&str>) -> axum::response::Response {
    let h = wrapt(router());
    let mut b = Request::builder()
        .uri("/w-reval")
        .header("x-who", who)
        .header("x-access", access);
    if let Some(inm) = inm {
        b = b.header(header::IF_NONE_MATCH, inm);
    }
    send(&h.app, b.body(Body::empty()).unwrap()).await
}

#[tokio::test]
async fn a_revalidatable_body_answers_304_to_its_own_validator_and_is_private() {
    let first = reval("ann", "editor", None).await;
    assert_eq!(first.status(), StatusCode::OK);
    assert_eq!(first.headers()[header::CACHE_CONTROL], "private, no-cache");
    let etag = first.headers()[header::ETAG].to_str().unwrap().to_owned();
    assert_ne!(
        etag, "\"13\"",
        "the validator must include more than the version"
    );
    for value in [
        etag.clone(),
        format!("W/{etag}"),
        format!("\"1\", {etag}"),
        "*".into(),
    ] {
        let res = reval("ann", "editor", Some(&value)).await;
        assert_eq!(res.status(), StatusCode::NOT_MODIFIED, "{value}");
        assert_eq!(res.headers()[header::ETAG].to_str().unwrap(), etag);
        assert_eq!(res.headers()[header::CACHE_CONTROL], "private, no-cache");
        assert!(body_bytes(res).await.is_empty());
    }
}

#[tokio::test]
async fn the_bare_version_tag_never_matches_a_revalidatable_body() {
    let res = reval("ann", "editor", Some("\"13\"")).await;
    assert_eq!(res.status(), StatusCode::OK);
}

#[tokio::test]
async fn a_second_principal_never_receives_the_first_ones_304() {
    let first = reval("ann", "editor", None).await;
    let etag = first.headers()[header::ETAG].to_str().unwrap().to_owned();
    let other = reval("bob", "viewer", Some(&etag)).await;
    assert_eq!(other.status(), StatusCode::OK);
    assert_ne!(other.headers()[header::ETAG].to_str().unwrap(), etag);
    let body = body_json(other).await;
    assert_eq!(
        (&body["who"], &body["role"]),
        (&json!("bob"), &json!("viewer"))
    );
}

#[tokio::test]
async fn a_principal_whose_access_changed_gets_a_200() {
    let before = reval("ann", "editor", None).await;
    let etag = before.headers()[header::ETAG].to_str().unwrap().to_owned();
    let after = reval("ann", "none", Some(&etag)).await;
    assert_eq!(after.status(), StatusCode::OK);
    assert_eq!(body_json(after).await["role"], "none");
}

#[tokio::test]
async fn a_revalidatable_etag_still_works_as_if_match() {
    let first = reval("ann", "editor", None).await;
    let etag = first.headers()[header::ETAG].to_str().unwrap().to_owned();
    let h = wrapt(router());
    let req = Request::builder()
        .method("PATCH")
        .uri("/w-reval")
        .header(header::IF_MATCH, etag)
        .body(Body::empty())
        .unwrap();
    let res = send(&h.app, req).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(body_json(res).await["expected"], 13);
}

#[tokio::test]
async fn responses_without_the_opt_in_stay_no_store() {
    let h = wrapt(router());
    let req = Request::builder()
        .uri("/w-access")
        .body(Body::empty())
        .unwrap();
    let res = send(&h.app, req).await;
    assert_eq!(res.headers()[header::CACHE_CONTROL], "no-store");
}
