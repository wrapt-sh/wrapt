//! Lists, resources and pagination against a mock server (DT7a D4, D5): lazy pages, the cursor,
//! exact item bytes, the resource catalogue and the invoice lines.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use std::sync::Arc;

use futures_util::{Stream, StreamExt, TryStreamExt};
use proptest::prelude::*;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};
use wrapt_core::time::{Clock, ManualClock, Timestamp};
use wrapt_integrations_stripe::{
    Fetched, ListParams, RawObject, Resource, StripeClient, StripeError,
};

const NOW: &str = "2026-10-27T12:30:00Z";

struct Rig {
    server: MockServer,
    client: StripeClient,
}

async fn rig() -> Rig {
    let server = MockServer::start().await;
    let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(NOW.parse::<Timestamp>().unwrap()));
    let client = common::client_for(&server.uri(), clock);
    Rig { server, client }
}

fn page(ids: &[&str], has_more: bool) -> String {
    let data: Vec<String> = ids
        .iter()
        .map(|i| format!(r#"{{"id":"{i}","object":"thing"}}"#))
        .collect();
    format!(
        r#"{{"object":"list","data":[{}],"has_more":{has_more}}}"#,
        data.join(",")
    )
}

fn json(body: String) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_string(body)
}

async fn requests(server: &MockServer) -> Vec<Request> {
    server.received_requests().await.unwrap()
}

fn query_of(r: &Request) -> Vec<(String, String)> {
    r.url
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

fn has(r: &Request, k: &str, v: &str) -> bool {
    query_of(r).iter().any(|(a, b)| a == k && b == v)
}

fn lacks(r: &Request, k: &str) -> bool {
    query_of(r).iter().all(|(a, _)| a != k)
}

async fn ids<S>(s: S) -> Vec<String>
where
    S: Stream<Item = Result<Fetched<RawObject>, StripeError>>,
{
    s.map_ok(|f| f.value.id().unwrap().to_owned())
        .try_collect()
        .await
        .unwrap()
}

#[tokio::test]
async fn pages_follow_the_last_id_with_limit_100() {
    let r = rig().await;
    Mock::given(method("GET"))
        .and(path("/v1/things"))
        .and(query_param("starting_after", "b"))
        .respond_with(json(page(&["c"], false)))
        .mount(&r.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/things"))
        .respond_with(json(page(&["a", "b"], true)))
        .mount(&r.server)
        .await;
    let got = ids(r.client.list("/v1/things", ListParams::default())).await;
    assert_eq!(got, ["a", "b", "c"]);
    let seen = requests(&r.server).await;
    assert_eq!(seen.len(), 2);
    assert!(has(&seen[0], "limit", "100"));
    assert!(lacks(&seen[0], "starting_after"));
    assert!(has(&seen[1], "limit", "100"));
    assert!(has(&seen[1], "starting_after", "b"));
}

#[tokio::test]
async fn the_limit_can_be_overridden_within_1_to_100() {
    let r = rig().await;
    Mock::given(method("GET"))
        .respond_with(json(page(&["a"], false)))
        .mount(&r.server)
        .await;
    let p = ListParams {
        limit: Some(7),
        ..ListParams::default()
    };
    assert_eq!(ids(r.client.list("/v1/things", p)).await, ["a"]);
    assert!(has(&requests(&r.server).await[0], "limit", "7"));
}

#[tokio::test]
async fn a_limit_of_0_or_over_100_is_refused_without_a_request() {
    let r = rig().await;
    for limit in [0, 101, 1000] {
        let p = ListParams {
            limit: Some(limit),
            ..ListParams::default()
        };
        let out: Vec<_> = r.client.list("/v1/things", p).collect().await;
        assert_eq!(out.len(), 1, "{limit}");
        assert!(
            matches!(out[0], Err(StripeError::InvalidRequest(_))),
            "{limit}"
        );
    }
    assert!(requests(&r.server).await.is_empty());
}

#[tokio::test]
async fn the_stream_is_lazy() {
    let r = rig().await;
    Mock::given(method("GET"))
        .and(path("/v1/things"))
        .respond_with(json(page(&["a", "b"], true)))
        .mount(&r.server)
        .await;
    let mut s = r.client.list("/v1/things", ListParams::default());
    assert!(
        requests(&r.server).await.is_empty(),
        "nothing before the first poll"
    );
    let first = s.next().await.unwrap().unwrap();
    assert_eq!(first.value.id(), Some("a"));
    assert_eq!(requests(&r.server).await.len(), 1);
    let second = s.next().await.unwrap().unwrap();
    assert_eq!(second.value.id(), Some("b"));
    assert_eq!(
        requests(&r.server).await.len(),
        1,
        "the second item is from the same page"
    );
}

#[tokio::test]
async fn it_stops_on_has_more_false() {
    let r = rig().await;
    Mock::given(method("GET"))
        .respond_with(json(page(&["a"], false)))
        .mount(&r.server)
        .await;
    assert_eq!(
        ids(r.client.list("/v1/things", ListParams::default())).await,
        ["a"]
    );
    assert_eq!(requests(&r.server).await.len(), 1);
}

#[tokio::test]
async fn it_stops_on_an_empty_page_even_with_has_more() {
    let r = rig().await;
    Mock::given(method("GET"))
        .respond_with(json(page(&[], true)))
        .mount(&r.server)
        .await;
    assert!(
        ids(r.client.list("/v1/things", ListParams::default()))
            .await
            .is_empty()
    );
    assert_eq!(requests(&r.server).await.len(), 1);
}

#[tokio::test]
async fn an_error_page_is_yielded_once_and_ends_the_stream() {
    let r = rig().await;
    Mock::given(method("GET"))
        .and(query_param("starting_after", "b"))
        .respond_with(ResponseTemplate::new(400).set_body_string("{}"))
        .mount(&r.server)
        .await;
    Mock::given(method("GET"))
        .respond_with(json(page(&["a", "b"], true)))
        .mount(&r.server)
        .await;
    let mut s = r.client.list("/v1/things", ListParams::default());
    assert!(s.next().await.unwrap().is_ok());
    assert!(s.next().await.unwrap().is_ok());
    assert!(matches!(
        s.next().await.unwrap(),
        Err(StripeError::InvalidRequest(_))
    ));
    assert!(s.next().await.is_none());
    assert!(s.next().await.is_none());
    assert_eq!(requests(&r.server).await.len(), 2);
}

#[tokio::test]
async fn a_malformed_page_is_a_bad_response() {
    let r = rig().await;
    Mock::given(method("GET"))
        .respond_with(json(r#"{"object":"list"}"#.to_owned()))
        .mount(&r.server)
        .await;
    let out: Vec<_> = r
        .client
        .list("/v1/things", ListParams::default())
        .collect()
        .await;
    assert_eq!(out.len(), 1);
    assert!(matches!(out[0], Err(StripeError::BadResponse(_))));
}

#[tokio::test]
async fn each_item_is_its_exact_bytes_with_the_page_metadata() {
    let r = rig().await;
    let a = r#"{ "id" : "a",  "zeta":1,"alpha" : [1, 2] ,"object":"thing"}"#;
    let b = r#"{"object":"thing","id":"b"}"#;
    let body = format!(r#"{{ "data" : [ {a} , {b} ] , "has_more":false, "object":"list"}}"#);
    Mock::given(method("GET"))
        .respond_with(json(body).insert_header("request-id", "req_DT7aPage1"))
        .mount(&r.server)
        .await;
    let items: Vec<_> = r
        .client
        .list("/v1/things", ListParams::default())
        .try_collect()
        .await
        .unwrap();
    assert_eq!(items[0].value.get(), a);
    assert_eq!(items[1].value.get(), b);
    for item in &items {
        assert_eq!(item.request_id.as_deref(), Some("req_DT7aPage1"));
        assert_eq!(item.fetched_at, NOW.parse::<Timestamp>().unwrap());
        assert_eq!(item.api_version, r.client.api_version());
        assert!(!item.replayed);
    }
}

#[tokio::test]
async fn it_resumes_and_passes_windows_and_extra_parameters() {
    let r = rig().await;
    Mock::given(method("GET"))
        .respond_with(json(page(&["z"], false)))
        .mount(&r.server)
        .await;
    let p = ListParams {
        starting_after: Some("cus_resume".to_owned()),
        created_gte: Some(1_700_000_000),
        created_lt: Some(1_800_000_000),
        extra: vec![
            ("status".to_owned(), "all".to_owned()),
            ("expand[]".to_owned(), "data.x".to_owned()),
        ],
        ..ListParams::default()
    };
    assert_eq!(ids(r.client.list("/v1/things", p)).await, ["z"]);
    let q = &requests(&r.server).await[0];
    assert!(has(q, "starting_after", "cus_resume"));
    assert!(has(q, "created[gte]", "1700000000"));
    assert!(has(q, "created[lt]", "1800000000"));
    assert!(has(q, "status", "all"));
    assert!(has(q, "expand[]", "data.x"));
    assert!(has(q, "limit", "100"));
}

/// One call per resource: the list path and the exact parameters it sent.
async fn list_request(r: &Rig, resource: Resource, p: ListParams) -> Request {
    let before = requests(&r.server).await.len();
    let out: Vec<_> = r.client.list_resource(resource, p).collect().await;
    assert!(out.iter().all(Result::is_ok), "{resource:?}");
    let seen = requests(&r.server).await;
    assert_eq!(seen.len(), before + 1, "{resource:?}");
    seen.last().unwrap().clone()
}

#[tokio::test]
async fn every_resource_lists_at_its_path_with_its_defaults() {
    let r = rig().await;
    Mock::given(method("GET"))
        .respond_with(json(page(&[], false)))
        .mount(&r.server)
        .await;
    let plain = [
        (Resource::Customers, "/v1/customers"),
        (Resource::Products, "/v1/products"),
        (Resource::Invoices, "/v1/invoices"),
        (Resource::InvoiceItems, "/v1/invoiceitems"),
        (Resource::CreditNotes, "/v1/credit_notes"),
        (Resource::BalanceTransactions, "/v1/balance_transactions"),
        (Resource::CheckoutSessions, "/v1/checkout/sessions"),
        (Resource::Events, "/v1/events"),
    ];
    for (res, want) in plain {
        let q = list_request(&r, res, ListParams::default()).await;
        assert_eq!(q.url.path(), want, "{res:?}");
        assert_eq!(res.list_path(), want);
        assert_eq!(
            query_of(&q),
            [("limit".to_owned(), "100".to_owned())],
            "{res:?}"
        );
    }
    let q = list_request(&r, Resource::Prices, ListParams::default()).await;
    assert_eq!(q.url.path(), "/v1/prices");
    assert!(has(&q, "expand[]", "data.tiers"));
    let q = list_request(&r, Resource::Subscriptions, ListParams::default()).await;
    assert_eq!(q.url.path(), "/v1/subscriptions");
    assert!(has(&q, "status", "all"));
    let q = list_request(&r, Resource::Charges, ListParams::default()).await;
    assert_eq!(q.url.path(), "/v1/charges");
    assert!(has(&q, "expand[]", "data.balance_transaction"));
    let q = list_request(&r, Resource::Refunds, ListParams::default()).await;
    assert_eq!(q.url.path(), "/v1/refunds");
    assert!(lacks(&q, "charge"));
}

#[tokio::test]
async fn a_caller_status_replaces_the_subscription_default() {
    let r = rig().await;
    Mock::given(method("GET"))
        .respond_with(json(page(&[], false)))
        .mount(&r.server)
        .await;
    let p = ListParams {
        extra: vec![("status".to_owned(), "active".to_owned())],
        ..ListParams::default()
    };
    let q = list_request(&r, Resource::Subscriptions, p).await;
    let statuses: Vec<_> = query_of(&q)
        .into_iter()
        .filter(|(k, _)| k == "status")
        .collect();
    assert_eq!(statuses, [("status".to_owned(), "active".to_owned())]);
}

#[tokio::test]
async fn subscription_items_need_a_subscription() {
    let r = rig().await;
    Mock::given(method("GET"))
        .respond_with(json(page(&["si_1"], false)))
        .mount(&r.server)
        .await;
    let out: Vec<_> = r
        .client
        .list_resource(Resource::SubscriptionItems, ListParams::default())
        .collect()
        .await;
    assert_eq!(out.len(), 1);
    assert!(matches!(out[0], Err(StripeError::InvalidRequest(_))));
    assert!(requests(&r.server).await.is_empty());
    let out: Vec<_> = r
        .client
        .list_subscription_items("", ListParams::default())
        .collect()
        .await;
    assert!(matches!(out[0], Err(StripeError::InvalidRequest(_))));
    assert!(requests(&r.server).await.is_empty());

    let got = ids(r
        .client
        .list_subscription_items("sub_1", ListParams::default()))
    .await;
    assert_eq!(got, ["si_1"]);
    let q = &requests(&r.server).await[0];
    assert_eq!(q.url.path(), "/v1/subscription_items");
    assert!(has(q, "subscription", "sub_1"));
}

#[tokio::test]
async fn refunds_take_an_optional_charge() {
    let r = rig().await;
    Mock::given(method("GET"))
        .respond_with(json(page(&[], false)))
        .mount(&r.server)
        .await;
    assert!(
        ids(r.client.list_refunds(Some("ch_1"), ListParams::default()))
            .await
            .is_empty()
    );
    assert!(
        ids(r.client.list_refunds(None, ListParams::default()))
            .await
            .is_empty()
    );
    let seen = requests(&r.server).await;
    assert_eq!(seen[0].url.path(), "/v1/refunds");
    assert!(has(&seen[0], "charge", "ch_1"));
    assert!(lacks(&seen[1], "charge"));
}

#[tokio::test]
async fn every_resource_retrieves_at_its_path_with_its_expansions() {
    let r = rig().await;
    Mock::given(method("GET"))
        .respond_with(json(r#"{"id":"x_1","object":"thing"}"#.to_owned()))
        .mount(&r.server)
        .await;
    let cases = [
        (Resource::Customers, "/v1/customers/x_1", None),
        (Resource::Products, "/v1/products/x_1", None),
        (Resource::Prices, "/v1/prices/x_1", Some("tiers")),
        (Resource::Subscriptions, "/v1/subscriptions/x_1", None),
        (
            Resource::SubscriptionItems,
            "/v1/subscription_items/x_1",
            None,
        ),
        (Resource::Invoices, "/v1/invoices/x_1", None),
        (Resource::InvoiceItems, "/v1/invoiceitems/x_1", None),
        (
            Resource::Charges,
            "/v1/charges/x_1",
            Some("balance_transaction"),
        ),
        (Resource::Refunds, "/v1/refunds/x_1", None),
        (Resource::CreditNotes, "/v1/credit_notes/x_1", None),
        (
            Resource::BalanceTransactions,
            "/v1/balance_transactions/x_1",
            None,
        ),
        (
            Resource::CheckoutSessions,
            "/v1/checkout/sessions/x_1",
            None,
        ),
        (Resource::Events, "/v1/events/x_1", None),
    ];
    for (res, want, expand) in cases {
        let got = r
            .client
            .retrieve_resource(res, "x_1")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got.value.id(), Some("x_1"));
        let q = requests(&r.server).await.pop().unwrap();
        assert_eq!(q.url.path(), want, "{res:?}");
        assert_eq!(res.retrieve_path("x_1").unwrap(), want);
        let expected: Vec<(String, String)> = expand
            .map(|e| ("expand[]".to_owned(), e.to_owned()))
            .into_iter()
            .collect();
        assert_eq!(query_of(&q), expected, "{res:?}");
    }
}

#[tokio::test]
async fn retrieving_a_missing_object_is_none() {
    let r = rig().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404).set_body_string("{}"))
        .mount(&r.server)
        .await;
    assert!(
        r.client
            .retrieve_resource(Resource::Customers, "cus_9")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn an_id_is_one_path_segment() {
    let r = rig().await;
    Mock::given(method("GET"))
        .respond_with(json(r#"{"id":"x","object":"thing"}"#.to_owned()))
        .mount(&r.server)
        .await;
    for id in ["a/b", "a?b=c", "a#b", "a b", "../x", "%2e%2e", "é"] {
        let _ = r.client.retrieve_resource(Resource::Customers, id).await;
    }
    for id in ["", ".", ".."] {
        assert!(matches!(
            r.client.retrieve_resource(Resource::Customers, id).await,
            Err(StripeError::InvalidRequest(_))
        ));
    }
    for q in requests(&r.server).await {
        assert!(q.url.path().starts_with("/v1/customers/"), "{}", q.url);
        assert_eq!(q.url.path().matches('/').count(), 3, "{}", q.url);
        assert_eq!(q.url.query(), None);
        assert_eq!(q.url.fragment(), None);
    }
    assert_eq!(
        Resource::Customers.retrieve_path("a/b?c").unwrap(),
        "/v1/customers/a%2Fb%3Fc"
    );
    assert_eq!(
        Resource::Customers.retrieve_path("cus_A-1.x~").unwrap(),
        "/v1/customers/cus_A-1.x~"
    );
}

/// An invoice as `retrieve` or a list gave it: with the metadata of its own response.
fn wrap(object: RawObject) -> Fetched<RawObject> {
    Fetched {
        value: object,
        fetched_at: "2026-10-20T08:00:00Z".parse::<Timestamp>().unwrap(),
        api_version: "2024-11-20.acacia".to_owned(),
        request_id: Some("req_DT7aInvoice".to_owned()),
        replayed: false,
        served_version: Some("2024-11-20.acacia".to_owned()),
    }
}

fn invoice(lines: Option<&str>) -> Fetched<RawObject> {
    let body = match lines {
        Some(l) => format!(r#"{{"id":"in_1","object":"invoice","lines":{l}}}"#),
        None => r#"{"id":"in_1","object":"invoice"}"#.to_owned(),
    };
    wrap(RawObject::from_body(body.into()).unwrap())
}

#[tokio::test]
async fn invoice_lines_make_no_request_when_the_embedded_page_is_complete() {
    let r = rig().await;
    let l1 = r#"{"id":"il_1", "object":"line_item"}"#;
    let l2 = r#"{"id":"il_2","object":"line_item"}"#;
    let inv = invoice(Some(&format!(
        r#"{{"object":"list","data":[{l1},{l2}],"has_more":false,"url":"/v1/invoices/in_1/lines"}}"#
    )));
    let items: Vec<_> = r.client.invoice_lines(&inv).try_collect().await.unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].value.get(), l1);
    assert_eq!(items[1].value.get(), l2);
    assert!(requests(&r.server).await.is_empty());
}

#[tokio::test]
async fn embedded_lines_inherit_the_invoices_metadata_and_continuations_keep_their_own() {
    let r = rig().await;
    Mock::given(method("GET"))
        .and(path("/v1/invoices/in_1/lines"))
        .respond_with(json(page(&["il_3"], false)).insert_header("Request-Id", "req_DT7aPageTwo"))
        .mount(&r.server)
        .await;
    let inv = invoice(Some(
        r#"{"object":"list","data":[{"id":"il_1"},{"id":"il_2"}],"has_more":true}"#,
    ));
    let items: Vec<_> = r.client.invoice_lines(&inv).try_collect().await.unwrap();
    assert_eq!(items.len(), 3);
    for embedded in &items[..2] {
        assert_eq!(embedded.fetched_at, inv.fetched_at);
        assert_ne!(embedded.fetched_at, NOW.parse::<Timestamp>().unwrap());
        assert_eq!(embedded.api_version, inv.api_version);
        assert_eq!(embedded.request_id.as_deref(), Some("req_DT7aInvoice"));
    }
    assert_eq!(items[2].fetched_at, NOW.parse::<Timestamp>().unwrap());
    assert_eq!(items[2].request_id.as_deref(), Some("req_DT7aPageTwo"));
}

#[tokio::test]
async fn has_more_with_no_embedded_lines_continues_from_the_first_page() {
    let r = rig().await;
    Mock::given(method("GET"))
        .and(path("/v1/invoices/in_1/lines"))
        .and(query_param("starting_after", "il_2"))
        .respond_with(json(page(&["il_3"], false)))
        .mount(&r.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/invoices/in_1/lines"))
        .respond_with(json(page(&["il_1", "il_2"], true)))
        .mount(&r.server)
        .await;
    let inv = invoice(Some(r#"{"object":"list","data":[],"has_more":true}"#));
    let got = ids(r.client.invoice_lines(&inv)).await;
    assert_eq!(got, ["il_1", "il_2", "il_3"]);
    let seen = requests(&r.server).await;
    assert_eq!(seen.len(), 2);
    assert!(
        lacks(&seen[0], "starting_after"),
        "the first page has no cursor"
    );
    assert!(has(&seen[0], "limit", "100"));
    assert!(has(&seen[1], "starting_after", "il_2"));
}

#[tokio::test]
async fn invoice_lines_continue_after_the_last_embedded_line() {
    let r = rig().await;
    Mock::given(method("GET"))
        .and(path("/v1/invoices/in_1/lines"))
        .and(query_param("starting_after", "il_2"))
        .respond_with(json(page(&["il_3"], false)))
        .mount(&r.server)
        .await;
    let inv = invoice(Some(
        r#"{"object":"list","data":[{"id":"il_1"},{"id":"il_2"}],"has_more":true}"#,
    ));
    let mut s = r.client.invoice_lines(&inv);
    assert_eq!(s.next().await.unwrap().unwrap().value.id(), Some("il_1"));
    assert_eq!(s.next().await.unwrap().unwrap().value.id(), Some("il_2"));
    assert!(
        requests(&r.server).await.is_empty(),
        "lazy: embedded lines first"
    );
    assert_eq!(s.next().await.unwrap().unwrap().value.id(), Some("il_3"));
    assert!(s.next().await.is_none());
    assert_eq!(requests(&r.server).await.len(), 1);
}

#[tokio::test]
async fn an_invoice_without_lines_or_id_is_refused_locally() {
    let r = rig().await;
    let no_lines = invoice(None);
    let no_id = wrap(
        RawObject::from_body(r#"{"object":"invoice","lines":{"data":[],"has_more":false}}"#.into())
            .unwrap(),
    );
    let bad_lines = invoice(Some(r#"{"nope":1}"#));
    for inv in [no_lines, no_id, bad_lines] {
        let out: Vec<_> = r.client.invoice_lines(&inv).collect().await;
        assert_eq!(out.len(), 1);
        assert!(matches!(out[0], Err(StripeError::BadResponse(_))));
    }
    assert!(requests(&r.server).await.is_empty());
}

#[tokio::test]
async fn list_events_sends_each_type_and_the_window() {
    let r = rig().await;
    Mock::given(method("GET"))
        .respond_with(json(page(&["evt_1"], false)))
        .mount(&r.server)
        .await;
    let got = ids(r.client.list_events(
        Some(1_700_000_000),
        &["invoice.paid", "customer.subscription.updated"],
    ))
    .await;
    assert_eq!(got, ["evt_1"]);
    let q = &requests(&r.server).await[0];
    assert_eq!(q.url.path(), "/v1/events");
    let types: Vec<_> = query_of(q)
        .into_iter()
        .filter(|(k, _)| k == "types[]")
        .map(|(_, v)| v)
        .collect();
    assert_eq!(types, ["invoice.paid", "customer.subscription.updated"]);
    assert!(has(q, "created[gte]", "1700000000"));
}

#[tokio::test]
async fn list_events_takes_1_to_20_types() {
    let r = rig().await;
    Mock::given(method("GET"))
        .respond_with(json(page(&[], false)))
        .mount(&r.server)
        .await;
    let names: Vec<String> = (0..21).map(|i| format!("a.b{i}")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    for bad in [&refs[..0], &refs[..21]] {
        let out: Vec<_> = r.client.list_events(None, bad).collect().await;
        assert_eq!(out.len(), 1);
        assert!(matches!(out[0], Err(StripeError::InvalidRequest(_))));
    }
    assert!(requests(&r.server).await.is_empty());
    assert!(
        ids(r.client.list_events(None, &refs[..20]))
            .await
            .is_empty()
    );
    let q = &requests(&r.server).await[0];
    assert_eq!(
        query_of(q).iter().filter(|(k, _)| k == "types[]").count(),
        20
    );
    assert!(lacks(q, "created[gte]"));
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(16))]

    /// Any number of objects and any page size: every object once, in order.
    #[test]
    fn every_object_is_yielded_once_in_order(count in 0_usize..=250, size in 1_u32..=100) {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let all: Vec<String> = (0..count).map(|i| format!("obj_{i:04}")).collect();
        let served = all.clone();
        let got = rt.block_on(async move {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/v1/things"))
                .respond_with(move |req: &Request| {
                    let q = query_of(req);
                    let limit: usize = q.iter().find(|(k, _)| k == "limit").unwrap().1.parse().unwrap();
                    let start = q
                        .iter()
                        .find(|(k, _)| k == "starting_after")
                        .map_or(0, |(_, v)| served.iter().position(|s| s == v).unwrap() + 1);
                    let end = (start + limit).min(served.len());
                    let slice: Vec<&str> = served[start..end].iter().map(String::as_str).collect();
                    json(page(&slice, end < served.len()))
                })
                .mount(&server)
                .await;
            let clock: Arc<dyn Clock> =
                Arc::new(ManualClock::new(NOW.parse::<Timestamp>().unwrap()));
            let client = common::client_for(&server.uri(), clock);
            let p = ListParams { limit: Some(size), ..ListParams::default() };
            ids(client.list("/v1/things", p)).await
        });
        prop_assert_eq!(got, all);
    }
}
