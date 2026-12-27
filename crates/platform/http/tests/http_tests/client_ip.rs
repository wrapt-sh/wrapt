//! The client address behind trusted proxies (`[http] trusted_proxy_hops`, ADR-0009).
//! Behind Cloudflare, cloudflared and Envoy the socket peer is Envoy; the client is the entry
//! that many places from the right of `X-Forwarded-For`.

#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use std::net::{IpAddr, SocketAddr};

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, header};
use axum::routing::{get, post};
use governor::clock::FakeRelativeClock;
use support::{Wrapt, authenticated, config, send, wrapt_cx};
use wrapt_core::principal::PrincipalKind;
use wrapt_http::ratelimit::{RateLimitConfig, RateQuota};
use wrapt_http::testing::StaticAuthenticator;
use wrapt_http::{HttpConfig, RouteTable};

const ENVOY: &str = "10.0.0.9:41000";
const TOKEN: &str = "pat-fictional";

fn router() -> Router {
    async fn ok() -> &'static str {
        "ok"
    }
    Router::new()
        .route("/me", get(ok))
        .route("/auth/login", post(ok))
}

fn fx(hops: u8, anonymous_auth: RateQuota) -> Wrapt {
    let mut cfg: HttpConfig = config();
    cfg.trusted_proxy_hops = hops;
    cfg.rate_limits = RateLimitConfig {
        anonymous_auth,
        ..RateLimitConfig::default()
    };
    let auth = StaticAuthenticator::new().with_token(TOKEN, authenticated(PrincipalKind::Pat));
    let clock = FakeRelativeClock::default();
    wrapt_cx(router(), &RouteTable::new(), cfg, auth, move |cx| {
        cx.with_rate_limit_clock(clock)
    })
}

fn request(method: &str, path: &str, forwarded_for: &[&str]) -> Request<Body> {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"));
    for value in forwarded_for {
        builder = builder.header("x-forwarded-for", *value);
    }
    let mut req = builder.body(Body::empty()).unwrap();
    let peer: SocketAddr = ENVOY.parse().unwrap();
    req.extensions_mut().insert(ConnectInfo(peer));
    req
}

async fn seen_ip(hops: u8, forwarded_for: &[&str]) -> Option<IpAddr> {
    let h = fx(hops, RateQuota::new(10, 60, 10));
    send(&h.app, request("GET", "/me", forwarded_for)).await;
    h.auth.last_credentials().unwrap().client_ip
}

fn ip(text: &str) -> Option<IpAddr> {
    Some(text.parse().unwrap())
}

#[tokio::test]
async fn zero_hops_keeps_the_socket_peer_and_ignores_the_header() {
    assert_eq!(seen_ip(0, &["203.0.113.7"]).await, ip("10.0.0.9"));
}

#[tokio::test]
async fn the_client_is_the_entry_hops_places_from_the_right() {
    // Cloudflare appended the client, Envoy appended cloudflared.
    assert_eq!(
        seen_ip(2, &["203.0.113.7, 10.0.0.113"]).await,
        ip("203.0.113.7")
    );
    assert_eq!(
        seen_ip(1, &["203.0.113.7, 10.0.0.113"]).await,
        ip("10.0.0.113")
    );
}

#[tokio::test]
async fn entries_left_of_the_trusted_hops_are_ignored() {
    // The client sent its own X-Forwarded-For; Cloudflare and Envoy appended to it.
    assert_eq!(
        seen_ip(2, &["198.51.100.1, 192.0.2.200, 203.0.113.7, 10.0.0.113"]).await,
        ip("203.0.113.7")
    );
}

#[tokio::test]
async fn repeated_header_lines_form_one_list() {
    assert_eq!(
        seen_ip(2, &["198.51.100.1", "203.0.113.7,10.0.0.113"]).await,
        ip("203.0.113.7")
    );
}

#[tokio::test]
async fn ipv6_entries_are_parsed() {
    assert_eq!(
        seen_ip(2, &["2001:db8::7, 10.0.0.113"]).await,
        ip("2001:db8::7")
    );
}

#[tokio::test]
async fn too_few_entries_or_an_unparsable_one_fall_back_to_the_socket_peer() {
    assert_eq!(seen_ip(2, &["10.0.0.113"]).await, ip("10.0.0.9"));
    assert_eq!(seen_ip(2, &[]).await, ip("10.0.0.9"));
    assert_eq!(
        seen_ip(2, &["not-an-address, 10.0.0.113"]).await,
        ip("10.0.0.9")
    );
    assert_eq!(
        seen_ip(2, &["203.0.113.7:4000, 10.0.0.113"]).await,
        ip("10.0.0.9")
    );
}

#[tokio::test]
async fn the_login_limit_counts_each_forwarded_client_and_a_spoofed_entry_does_not_escape_it() {
    let h = fx(2, RateQuota::new(1, 60, 2));
    let login = |xff: &str| {
        let mut req = request("POST", "/auth/login", &[xff]);
        req.headers_mut().remove(header::AUTHORIZATION);
        req
    };
    for _ in 0..2 {
        assert_eq!(
            send(&h.app, login("203.0.113.7, 10.0.0.113"))
                .await
                .status(),
            200
        );
    }
    assert_eq!(
        send(&h.app, login("203.0.113.7, 10.0.0.113"))
            .await
            .status(),
        429
    );
    assert_eq!(
        send(&h.app, login("198.51.100.1, 203.0.113.7, 10.0.0.113"))
            .await
            .status(),
        429,
        "a client-supplied entry does not give a new bucket"
    );
    assert_eq!(
        send(&h.app, login("203.0.113.8, 10.0.0.113"))
            .await
            .status(),
        200,
        "another client behind the same proxy has its own bucket"
    );
}

// ---- the forwarded client on a sandbox listener behind a proxy (OV4g-P D4) ----

mod proxied {
    use super::*;
    use axum::http::HeaderMap;
    use sha2::{Digest, Sha256};
    use support::body_json;
    use wrapt_http::{PROXY_KEY_HEADER, ProxiedPaths};

    const KEY: &str = "proxy-key-fictional-0001";
    const PROXY: &str = "10.0.0.9:41000";

    fn digest(text: &str) -> [u8; 32] {
        Sha256::digest(text.as_bytes()).into()
    }

    /// Answers `<ip> <port> key=<whether the proxy key header arrived>`.
    async fn echo(ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap) -> String {
        format!(
            "{} {} key={}",
            addr.ip(),
            addr.port(),
            headers.contains_key(PROXY_KEY_HEADER)
        )
    }

    fn echo_router() -> Router {
        Router::new()
            .route("/a/claim", get(echo).post(echo))
            .route("/a/other", get(echo))
            .route("/mcp", get(echo))
    }

    fn paths(key: Option<&str>, peers: &[&str], hops: u8) -> ProxiedPaths {
        ProxiedPaths::new(
            ["/a/claim"],
            key.map(digest),
            peers.iter().map(|p| p.parse().unwrap()).collect(),
            hops,
        )
    }

    fn listener(trusted_hops: u8, proxied: Option<ProxiedPaths>) -> Wrapt {
        let mut cfg: HttpConfig = config();
        cfg.trusted_proxy_hops = trusted_hops;
        let auth = StaticAuthenticator::new().with_token(TOKEN, authenticated(PrincipalKind::Pat));
        wrapt_cx(
            echo_router(),
            &RouteTable::new(),
            cfg,
            auth,
            move |cx| match proxied {
                Some(p) => cx.with_proxied_paths(p),
                None => cx,
            },
        )
    }

    fn call(peer: &str, path: &str, key: Option<&str>, xff: &[&str]) -> Request<Body> {
        let mut builder = Request::builder()
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"));
        if let Some(key) = key {
            builder = builder.header(PROXY_KEY_HEADER, key);
        }
        for value in xff {
            builder = builder.header("x-forwarded-for", *value);
        }
        let mut req = builder.body(Body::empty()).unwrap();
        let peer: SocketAddr = peer.parse().unwrap();
        req.extensions_mut().insert(ConnectInfo(peer));
        req
    }

    async fn answer(h: &Wrapt, req: Request<Body>) -> (u16, String) {
        let res = send(&h.app, req).await;
        let status = res.status().as_u16();
        let body = support::body_bytes(res).await;
        (status, String::from_utf8(body.to_vec()).unwrap())
    }

    fn keyed() -> Wrapt {
        listener(0, Some(paths(Some(KEY), &["10.0.0.0/8"], 1)))
    }

    #[tokio::test]
    async fn the_right_key_on_an_exact_path_takes_the_forwarded_address_and_keeps_the_peer_port() {
        let h = listener(0, Some(paths(Some(KEY), &[], 1)));
        let (status, body) =
            answer(&h, call(PROXY, "/a/claim", Some(KEY), &["198.51.100.7"])).await;
        assert_eq!(
            (status, body.as_str()),
            (200, "198.51.100.7 41000 key=false")
        );
        let (_, body) = answer(
            &h,
            call(PROXY, "/a/claim?x=1", Some(KEY), &["198.51.100.7"]),
        )
        .await;
        assert_eq!(
            body, "198.51.100.7 41000 key=false",
            "a query string is allowed"
        );
    }

    #[tokio::test]
    async fn a_wrong_key_or_no_key_keeps_the_peer() {
        let h = listener(0, Some(paths(Some(KEY), &[], 1)));
        for key in [Some("wrong-key"), None] {
            let (status, body) = answer(&h, call(PROXY, "/a/claim", key, &["198.51.100.7"])).await;
            assert_eq!(status, 200);
            assert_eq!(body, "10.0.0.9 41000 key=false", "{key:?}");
        }
    }

    #[tokio::test]
    async fn a_configured_peer_without_a_key_is_the_proxy() {
        let h = listener(0, Some(paths(None, &["10.0.0.0/8"], 1)));
        let (_, body) = answer(&h, call(PROXY, "/a/claim", None, &["198.51.100.7"])).await;
        assert_eq!(body, "198.51.100.7 41000 key=false");
    }

    #[tokio::test]
    async fn loopback_is_never_the_proxy_whatever_the_peers_say() {
        let h = listener(0, Some(paths(None, &["127.0.0.0/8"], 1)));
        for peer in ["127.0.0.1:5000", "[::ffff:127.0.0.1]:5000"] {
            let (status, body) = answer(&h, call(peer, "/a/claim", None, &["198.51.100.7"])).await;
            assert_eq!(status, 200);
            assert!(
                body.starts_with("127.0.0.1 5000") || body.starts_with("::ffff:127.0.0.1 5000"),
                "{peer}: {body}"
            );
        }
    }

    #[tokio::test]
    async fn a_peer_outside_the_configured_networks_is_not_the_proxy() {
        let h = listener(0, Some(paths(None, &["10.0.0.5/32"], 1)));
        let (_, body) = answer(
            &h,
            call("10.1.0.9:42000", "/a/claim", None, &["198.51.100.7"]),
        )
        .await;
        assert_eq!(body, "10.1.0.9 42000 key=false");
        let (_, body) = answer(
            &h,
            call("10.0.0.5:42000", "/a/claim", None, &["198.51.100.7"]),
        )
        .await;
        assert_eq!(body, "198.51.100.7 42000 key=false");
    }

    #[tokio::test]
    async fn a_mapped_ipv4_peer_is_matched_as_its_ipv4_address() {
        let h = listener(0, Some(paths(None, &["10.0.0.0/8"], 1)));
        let (_, body) = answer(
            &h,
            call(
                "[::ffff:10.0.0.9]:42000",
                "/a/claim",
                None,
                &["198.51.100.7"],
            ),
        )
        .await;
        assert_eq!(body, "198.51.100.7 42000 key=false");
    }

    #[tokio::test]
    async fn a_proven_request_on_any_other_path_is_the_full_404_problem() {
        let h = keyed();
        for path in ["/a/claim/", "/a/other", "/A/CLAIM", "/a/x/../claim", "/mcp"] {
            let res = send(&h.app, call(PROXY, path, Some(KEY), &["198.51.100.7"])).await;
            assert_eq!(res.status(), 404, "{path}");
            assert_eq!(
                res.headers().get(header::CONTENT_TYPE).unwrap(),
                "application/problem+json",
                "{path}"
            );
            let request_id = res.headers().get("x-request-id").unwrap().clone();
            assert_eq!(
                res.headers().get(header::CACHE_CONTROL).unwrap(),
                "no-store",
                "{path}"
            );
            assert!(
                res.headers().contains_key("x-content-type-options"),
                "{path}"
            );
            assert!(
                res.headers().contains_key(header::CONTENT_SECURITY_POLICY),
                "{path}"
            );
            let body = body_json(res).await;
            assert_eq!(body["code"], "not_found", "{path}");
            assert_eq!(body["request_id"], request_id.to_str().unwrap(), "{path}");
        }
    }

    #[tokio::test]
    async fn without_proof_an_other_path_is_served_with_the_peer() {
        let h = keyed();
        let (status, body) = answer(
            &h,
            call("172.18.0.9:42000", "/a/other", None, &["198.51.100.7"]),
        )
        .await;
        assert_eq!((status, body.as_str()), (200, "172.18.0.9 42000 key=false"));
        let (status, _) = answer(&h, call("172.18.0.9:42000", "/mcp", Some("wrong"), &[])).await;
        assert_eq!(status, 200);
    }

    #[tokio::test]
    async fn the_entry_hops_places_from_the_right_is_the_client() {
        let h = keyed();
        let (_, body) = answer(
            &h,
            call(PROXY, "/a/claim", Some(KEY), &["203.0.113.9, 198.51.100.7"]),
        )
        .await;
        assert_eq!(body, "198.51.100.7 41000 key=false");
        let h = listener(0, Some(paths(Some(KEY), &[], 2)));
        let (_, body) = answer(
            &h,
            call(PROXY, "/a/claim", Some(KEY), &["203.0.113.9, 198.51.100.7"]),
        )
        .await;
        assert_eq!(body, "203.0.113.9 41000 key=false");
    }

    #[tokio::test]
    async fn a_garbage_or_missing_entry_keeps_the_peer() {
        let h = keyed();
        for xff in [&["not-an-address"][..], &["203.0.113.7:4000"], &[]] {
            let (status, body) = answer(&h, call(PROXY, "/a/claim", Some(KEY), xff)).await;
            assert_eq!(status, 200);
            assert_eq!(body, "10.0.0.9 41000 key=false", "{xff:?}");
        }
    }

    #[tokio::test]
    async fn the_handler_never_sees_the_proxy_key_header() {
        let h = keyed();
        for (peer, path, key) in [
            (PROXY, "/a/claim", Some(KEY)),
            ("172.18.0.9:42000", "/a/claim", Some("wrong")),
            ("172.18.0.9:42000", "/a/other", Some("wrong")),
            ("172.18.0.9:42000", "/mcp", Some(KEY)),
        ] {
            let (status, body) = answer(&h, call(peer, path, key, &["198.51.100.7"])).await;
            if status == 200 {
                assert!(body.ends_with("key=false"), "{peer} {path}: {body}");
            }
        }
        // A configured peer on a path that is not exact: refused, and no handler runs at all.
        let h = listener(0, Some(paths(None, &["10.0.0.0/8"], 1)));
        let (status, _) = answer(&h, call(PROXY, "/a/other", Some("x"), &[])).await;
        assert_eq!(status, 404);
    }

    #[tokio::test]
    async fn a_listener_with_trusted_hops_ignores_the_option() {
        let h = listener(1, Some(paths(Some(KEY), &["10.0.0.0/8"], 1)));
        // Hops apply as today: the entry one place from the right, on every path.
        let (_, body) = answer(
            &h,
            call(PROXY, "/a/other", Some(KEY), &["203.0.113.9, 198.51.100.7"]),
        )
        .await;
        assert_eq!(
            body, "198.51.100.7 41000 key=true",
            "the option is for hops = 0 only"
        );
    }

    #[tokio::test]
    async fn without_the_option_the_listener_is_as_before() {
        let h = listener(0, None);
        let (status, body) =
            answer(&h, call(PROXY, "/a/claim", Some(KEY), &["198.51.100.7"])).await;
        assert_eq!((status, body.as_str()), (200, "10.0.0.9 41000 key=true"));
        let (status, _) = answer(&h, call(PROXY, "/a/other", Some(KEY), &[])).await;
        assert_eq!(status, 200);
    }
}
