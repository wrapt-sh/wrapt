//! The sandbox listener (KR10b K9.2, D17), over TCP through `wrapt_app::cli::serve`: agent
//! tokens work there only, with their sandbox id; human credentials do not; `/api/internal` is
//! empty on both listeners; without `sandbox_listen` there is one listener. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::net::SocketAddr;
use std::time::Duration;

use serde_json::json;
use support::mcp::{self, ok_content, tool_names};
use support::{
    APP_ORIGIN, MAYA, TOM, TestApp, authenticate, build_on, config, grant_platform_roles, http_app,
    load_fixture_people, raw_with_host, sign_in,
};
use tokio_util::sync::CancellationToken;
use wrapt_app::ProcessRole;
use wrapt_testkit::TestDb;

/// A free loopback address, found by binding port 0 and letting go of it.
fn free_addr() -> SocketAddr {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
}

async fn app(settings: &[(&str, &str)]) -> TestApp {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let cfg = config(&test, settings);
    let t = build_on(test, cfg, ProcessRole::Server, vec![]).await;
    t.app
        .jobs
        .sync(
            t.test.db(),
            &wrapt_core::Ctx::system("test", t.clock.clone()),
            wrapt_jobs::Generation(1),
        )
        .await
        .unwrap();
    load_fixture_people(&t).await;
    t
}

async fn wait_for(addr: SocketAddr) {
    for _ in 0..200 {
        if tokio::net::TcpStream::connect(addr).await.is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("nothing listens on {addr}");
}

async fn mcp_request(
    addr: SocketAddr,
    host: &str,
    token: Option<&str>,
    sandbox: Option<&str>,
    method: &str,
    tool: Option<&str>,
) -> support::Raw {
    let mut headers = mcp::envelope_headers(method, tool);
    if let Some(token) = token {
        headers.push(("Authorization".to_owned(), format!("Bearer {token}")));
    }
    if let Some(sandbox) = sandbox {
        headers.push(("X-Workplace-Sandbox".to_owned(), sandbox.to_owned()));
    }
    let headers: Vec<(&str, &str)> = headers
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let params = match tool {
        Some(name) => json!({"name": name, "arguments": {}}),
        None => json!({}),
    };
    raw_with_host(
        addr,
        host,
        "POST",
        "/mcp",
        &headers,
        &mcp::envelope_body(1, method, params),
    )
    .await
}

/// Runs `serve` on `t` until `check` is done, then stops it and requires a clean exit.
async fn serving<F, Fut>(t: &TestApp, listen: SocketAddr, check: F)
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let token = CancellationToken::new();
    let server = wrapt_app::cli::serve(&t.app, false, token.clone());
    let client = async {
        wait_for(listen).await;
        check().await;
        token.cancel();
    };
    let (result, ()) = tokio::join!(server, client);
    result.unwrap();
}

#[tokio::test]
async fn agent_tokens_work_on_the_sandbox_listener_only_and_with_their_sandbox_id() {
    let public = free_addr();
    let sandbox = free_addr();
    let t = app(&[
        ("WRAPT__SERVER__LISTEN", &public.to_string()),
        ("WRAPT__SERVER__SANDBOX_LISTEN", &sandbox.to_string()),
    ])
    .await;
    let creds = mcp::agent(&t, TOM, "sb-fictional-sandbox-1").await;
    let pat = mcp::pat(&t, TOM).await;
    // A browser session, from the in-process app.
    let session_app = http_app(&t);
    let cookie = sign_in(&session_app, MAYA).await;
    let _ = authenticate(&t, &cookie).await;
    let sandbox_host = sandbox.to_string();
    let public_host = public.to_string();

    serving(&t, public, || async {
        wait_for(sandbox).await;

        // The agent token with its sandbox id lists the platform tools and calls whoami.
        let res = mcp_request(
            sandbox,
            &sandbox_host,
            Some(&creds.token),
            Some(&creds.sandbox),
            "tools/list",
            None,
        )
        .await;
        assert_eq!(res.status, 200, "{}", res.body);
        assert_eq!(
            tool_names(&res.json()),
            ["links_list", "wrapt_get", "wrapt_whoami"]
        );
        let res = mcp_request(
            sandbox,
            &sandbox_host,
            Some(&creds.token),
            Some(&creds.sandbox),
            "tools/call",
            Some("wrapt_whoami"),
        )
        .await;
        assert_eq!(res.status, 200, "{}", res.body);
        let body = res.json();
        let me = ok_content(&body);
        assert_eq!(me["kind"], "agent");
        assert_eq!(me["user"]["handle"], "@tom");
        assert_eq!(me["agent"]["subject"]["ref"], "TH-1");

        // Another sandbox id, or none: 401.
        for other in [Some("sb-fictional-other"), None] {
            let res = mcp_request(
                sandbox,
                &sandbox_host,
                Some(&creds.token),
                other,
                "tools/list",
                None,
            )
            .await;
            assert_eq!(res.status, 401, "{other:?}: {}", res.body);
        }

        // The same token on the public listener: 401, with or without the header.
        for header in [Some(creds.sandbox.as_str()), None] {
            let res = mcp_request(
                public,
                &public_host,
                Some(&creds.token),
                header,
                "tools/list",
                None,
            )
            .await;
            assert_eq!(res.status, 401, "{header:?}: {}", res.body);
        }

        // A PAT and a session cookie are refused on the sandbox listener.
        let res = mcp_request(
            sandbox,
            &sandbox_host,
            Some(&pat),
            Some(&creds.sandbox),
            "tools/list",
            None,
        )
        .await;
        assert_eq!(res.status, 401, "{}", res.body);
        let mut headers = mcp::envelope_headers("tools/list", None);
        headers.push(("Cookie".to_owned(), cookie.clone()));
        headers.push(("Origin".to_owned(), APP_ORIGIN.to_owned()));
        let headers: Vec<(&str, &str)> = headers
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let res = raw_with_host(
            sandbox,
            &sandbox_host,
            "POST",
            "/mcp",
            &headers,
            &mcp::envelope_body(1, "tools/list", json!({})),
        )
        .await;
        assert_eq!(res.status, 401, "{}", res.body);

        // `/api/internal` has no route on either listener.
        for (addr, host) in [(sandbox, &sandbox_host), (public, &public_host)] {
            for method in ["GET", "POST"] {
                let res =
                    raw_with_host(addr, host, method, "/api/internal/anything", &[], "").await;
                assert_eq!(res.status, 404, "{method} {host}: {}", res.body);
            }
        }
        // The sandbox listener serves nothing else: no API, no auth, no OpenAPI.
        let bearer = format!("Bearer {}", creds.token);
        for path in [
            "/api/v1/openapi.json",
            "/api/health",
            "/auth/me",
            "/api/v1/users",
            "/api/v1/users:batchGet?handles=@maya",
        ] {
            let res = raw_with_host(
                sandbox,
                &sandbox_host,
                "GET",
                path,
                &[
                    ("Authorization", &bearer),
                    ("X-Workplace-Sandbox", &creds.sandbox),
                ],
                "",
            )
            .await;
            assert_eq!(res.status, 404, "{path}");
        }
    })
    .await;
}

#[tokio::test]
async fn without_sandbox_listen_only_one_listener_is_bound() {
    let public = free_addr();
    let would_be_sandbox = free_addr();
    let t = app(&[("WRAPT__SERVER__LISTEN", &public.to_string())]).await;
    assert_eq!(t.app.platform.server.sandbox_listen, None);
    serving(&t, public, || async {
        assert!(
            tokio::net::TcpStream::connect(would_be_sandbox)
                .await
                .is_err(),
            "nothing listens where a sandbox listener would be"
        );
        let res = raw_with_host(public, &public.to_string(), "GET", "/api/health", &[], "").await;
        assert_eq!(res.status, 200);
    })
    .await;
}

#[tokio::test]
async fn both_listeners_stop_on_the_shutdown_token() {
    let public = free_addr();
    let sandbox = free_addr();
    let t = app(&[
        ("WRAPT__SERVER__LISTEN", &public.to_string()),
        ("WRAPT__SERVER__SANDBOX_LISTEN", &sandbox.to_string()),
    ])
    .await;
    serving(&t, public, || async { wait_for(sandbox).await }).await;
    // `serving` returned: the supervisor drained both tasks and `serve` returned `Ok`.
    assert!(tokio::net::TcpStream::connect(public).await.is_err());
    assert!(tokio::net::TcpStream::connect(sandbox).await.is_err());
}
