//! OV4c T8 (plan D9), on the real sandbox listener with its idempotency layer: the tunnel identity
//! of a sandbox never reaches `api.idempotency`, a retry of a keyed call is ADR-0004's `409` (the
//! control plane then asks again with a new key), and a confirmed paired runner reads the console's
//! SSH CA with its proof and nothing else under `/console/*` or `/tickets/*`.

use uuid::Uuid;
use wrapt_http::HttpApp;
use wrapt_tunnel_api::TunnelCa;

use super::*;

const TUNNELS: &str = "/api/internal/sandbox/v1/tunnel-identities";
const SSH_CA: &str = "/api/internal/console/ssh-ca";

struct CaDir(std::path::PathBuf);

impl Drop for CaDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Paired {
    token: String,
    key: wrapt_runner_pairing::MachineKey,
}

struct Fixture {
    t: TestApp,
    sandbox: HttpApp,
    paired: Paired,
    _ca: CaDir,
}

async fn pairing(t: &TestApp, state: &str) -> Paired {
    let created = t
        .app
        .platform
        .identity
        .service_accounts()
        .create(
            &Ctx::system("test", t.clock.clone()),
            CreateServiceAccount {
                name: format!("runner-{}", Uuid::now_v7().simple()),
                scopes: vec!["sandbox:admin".parse::<Scope>().unwrap()],
                expires_in_days: None,
            },
        )
        .await
        .unwrap();
    let key = wrapt_runner_pairing::MachineKey::generate().unwrap();
    sqlx::query(
        "INSERT INTO threads.runner_pairing
            (id, profile, adopting, method, state, public_key, fingerprint, hostname, kind,
             backend_identity, account_id, account_name, created_at, confirmed_at)
         VALUES ($1, 'build-1', false, 'code', $6, $2, $3, 'build-1.example', 'docker',
                 'docker:fictional', $4, $5, now(), CASE WHEN $6 = 'confirmed' THEN now() END)",
    )
    .bind(Uuid::now_v7())
    .bind(key.public_line())
    .bind(key.fingerprint())
    .bind(created.id)
    .bind(&created.name)
    .bind(state)
    .execute(t.test.admin())
    .await
    .unwrap();
    // The sandbox below runs on `default`, to which the paired account is bound.
    sqlx::query(
        "INSERT INTO threads.runner_binding (profile, account, bound_at)
         VALUES ('default', $1, now())",
    )
    .bind(&created.name)
    .execute(t.test.admin())
    .await
    .unwrap();
    Paired {
        token: created.token,
        key,
    }
}

async fn fixture() -> Fixture {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let dir = std::env::temp_dir().join(format!("wrapt-app-tunnel-ca-{}", Uuid::now_v7()));
    TunnelCa::generate("2026-12-03T12:00:00Z".parse().unwrap())
        .unwrap()
        .write_dir(&dir)
        .unwrap();
    let ca = CaDir(dir);
    let dir_text = ca.0.to_string_lossy().into_owned();
    let mut cfg = config(
        &test,
        &[
            ("WRAPT__SERVER__SANDBOX_LISTEN", SANDBOX_LISTEN),
            ("WRAPT__THREADS__CONTROL_PLANE_ACCOUNTS", "control-plane"),
            ("WRAPT__THREADS__PAIRING__TUNNEL_CA_DIR", &dir_text),
        ],
    );
    cfg.console.ssh.ca_key = Some(wrapt_config::Secret::new(
        wrapt_console::generate_ssh_ca().unwrap().private_key,
    ));
    let t = build_on(test, cfg, wrapt_app::ProcessRole::Server, vec![]).await;
    load_fixture_people(&t).await;
    enable(&t).await;
    let thread = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO threads.thread
         (id, number, title, owner_id, created_by, updated_by, created_via, updated_via, agent, model,
          platform_project_id)
         VALUES ($1, 7, 'Tunnel fixture', $2, $2, $2, '{}', '{}', 'claude', 'fictional-model',
          '01930000-0000-7000-8000-00000000de01')",
    )
    .bind(thread)
    .bind(support::MAYA)
    .execute(t.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO threads.sandbox (id, thread_id, desired_state, state, generation)
         VALUES ('th-7', $1, 'running', 'ready', 1)",
    )
    .bind(thread)
    .execute(t.test.admin())
    .await
    .unwrap();
    let paired = pairing(&t, "confirmed").await;
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    Fixture {
        t,
        sandbox,
        paired,
        _ca: ca,
    }
}

/// A request of the paired runner, signed over the full target as sent.
fn signed(
    f: &Fixture,
    paired: &Paired,
    method: &str,
    path: &str,
    key: Option<&str>,
    body: Option<Value>,
) -> Request<Body> {
    let now = wrapt_core::time::Clock::now(&*f.t.clock)
        .as_jiff()
        .as_second();
    let proof = wrapt_runner_pairing::sign_proof(&paired.key, method, path, now);
    let mut b = Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {}", paired.token))
        .header("wrapt-runner-proof", proof);
    if let Some(key) = key {
        b = b.header("Idempotency-Key", key);
    }
    match body {
        Some(v) => b
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => b.body(Body::empty()).unwrap(),
    }
}

async fn stored(f: &Fixture) -> String {
    sqlx::query_scalar(
        "SELECT coalesce(string_agg(row_to_json(i)::text, ' '), '') FROM api.idempotency i",
    )
    .fetch_one(f.t.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn a_tunnel_identity_is_never_stored_and_a_retry_is_a_409_the_control_plane_asks_again_past()
{
    let f = Box::pin(fixture()).await;
    let body = json!({"sandbox": "th-7", "machine": "machine-1"});
    let first = send(
        &f.sandbox,
        signed(
            &f,
            &f.paired,
            "POST",
            TUNNELS,
            Some("tunnel-key-1"),
            Some(body.clone()),
        ),
        None,
    )
    .await;
    let status = first.status();
    assert_eq!(
        first.headers().get(header::CACHE_CONTROL).unwrap(),
        "no-store"
    );
    let first = body_json(first).await;
    assert_eq!(status, 200, "{first}");
    let key_pem = first["key_pem"].as_str().unwrap().to_owned();
    assert!(key_pem.contains("PRIVATE KEY"));

    // Whatever the layer kept, it holds no key and no PEM text at all.
    let rows = stored(&f).await;
    assert!(
        rows.contains("tunnel-key-1"),
        "the call was recorded: {rows}"
    );
    assert!(!rows.contains("key_pem"), "{rows}");
    assert!(!rows.contains("-----BEGIN"), "{rows}");
    assert!(!rows.contains("PRIVATE KEY"), "{rows}");

    // The retry with the same key is ADR-0004's 409 with the completed status.
    let replay = send(
        &f.sandbox,
        signed(
            &f,
            &f.paired,
            "POST",
            TUNNELS,
            Some("tunnel-key-1"),
            Some(body.clone()),
        ),
        None,
    )
    .await;
    assert_eq!(replay.status(), 409);
    let replay = body_json(replay).await;
    assert_eq!(replay["code"], "conflict", "{replay}");
    assert_eq!(replay["completed_status"], 200, "{replay}");
    assert!(replay.get("key_pem").is_none());

    // Asking again with a new key yields a fresh identity.
    let again = send(
        &f.sandbox,
        signed(
            &f,
            &f.paired,
            "POST",
            TUNNELS,
            Some("tunnel-key-2"),
            Some(body),
        ),
        None,
    )
    .await;
    let status = again.status();
    let again = body_json(again).await;
    assert_eq!(status, 200, "{again}");
    assert_ne!(again["key_pem"], first["key_pem"]);
    let rows = stored(&f).await;
    assert!(
        !rows.contains("-----BEGIN") && !rows.contains("key_pem"),
        "{rows}"
    );
}

#[tokio::test]
async fn a_paired_runner_reads_the_ssh_ca_with_its_proof_and_nothing_else_of_the_console() {
    let f = Box::pin(fixture()).await;

    let res = send(
        &f.sandbox,
        signed(&f, &f.paired, "GET", SSH_CA, None, None),
        None,
    )
    .await;
    let status = res.status();
    let body = body_json(res).await;
    assert_eq!(status, 200, "{body}");
    assert!(
        body["public_key"]
            .as_str()
            .unwrap()
            .starts_with("ssh-ed25519 ")
    );

    // The token without the machine's proof (a leaked token) is refused.
    let mut bare = signed(&f, &f.paired, "GET", SSH_CA, None, None);
    bare.headers_mut().remove("wrapt-runner-proof");
    let res = send(&f.sandbox, bare, None).await;
    assert_eq!(res.status(), 401);
    assert_eq!(body_json(res).await["code"], "runner_proof_invalid");
    // A proof for another path is no proof.
    let mut other = signed(&f, &f.paired, "GET", SSH_CA, None, None);
    let elsewhere = signed(
        &f,
        &f.paired,
        "GET",
        "/api/internal/console/previews",
        None,
        None,
    );
    let header_value = elsewhere
        .headers()
        .get("wrapt-runner-proof")
        .unwrap()
        .clone();
    other
        .headers_mut()
        .insert("wrapt-runner-proof", header_value);
    assert_eq!(send(&f.sandbox, other, None).await.status(), 401);

    // Every other console route and the tickets routes stay closed to it, proof or not.
    for (method, path) in [
        ("POST", "/api/internal/console/access"),
        ("POST", "/api/internal/console/tunnels"),
        ("POST", "/api/internal/console/recordings"),
        ("POST", "/api/internal/console/sessions"),
        ("POST", "/api/internal/console/previews"),
        ("POST", "/api/internal/console/previews:touch"),
        ("GET", "/api/internal/tickets/jwks"),
        ("POST", "/api/internal/tickets/x:consume"),
    ] {
        let body = (method == "POST").then(|| json!({}));
        let res = send(
            &f.sandbox,
            signed(
                &f,
                &f.paired,
                method,
                path,
                Some(&Uuid::now_v7().to_string()),
                body,
            ),
            None,
        )
        .await;
        assert_eq!(res.status(), 403, "{method} {path}");
    }
    // A write to the SSH CA path is not the read.
    let res = send(
        &f.sandbox,
        signed(
            &f,
            &f.paired,
            "POST",
            SSH_CA,
            Some("ca-key"),
            Some(json!({})),
        ),
        None,
    )
    .await;
    assert!(
        matches!(res.status().as_u16(), 403..=405),
        "{}",
        res.status()
    );
}

#[tokio::test]
async fn a_pending_paired_runner_is_refused_the_ssh_ca() {
    let f = Box::pin(fixture()).await;
    let pending = pairing(&f.t, "pending").await;
    let res = send(
        &f.sandbox,
        signed(&f, &pending, "GET", SSH_CA, None, None),
        None,
    )
    .await;
    assert_eq!(res.status(), 403);
    assert_eq!(body_json(res).await["code"], "runner_unconfirmed");
}
