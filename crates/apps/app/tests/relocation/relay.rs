//! The OIDC relay of the fenced target (OV4f Group D, plan D7): a test of a database provider is
//! forwarded to the source's callback (only `code` and `state`, never an open redirect); a test of a
//! provider the target configures in its file is exchanged by the target itself, with its own
//! client credentials, against Group C's mock identity provider, and the result is read back.

use axum::http::{StatusCode, header};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};
use wrapt_relocation::client::MemorySeqStore;
use wrapt_relocation::wire::receive_path;
use wrapt_relocation_api::protocol::ProviderTestResultV1;

use crate::fenced::{fenced_app, get, web_dir};
use crate::idp::{CLIENT_ID, CLIENT_SECRET, Idp};
use crate::support::body_text;
use crate::tgt::{SOURCE, Target};

fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

#[tokio::test]
async fn a_database_provider_test_is_forwarded_to_the_source_with_code_and_state_only() {
    let t = Target::new().await;
    t.connect().await;
    let web = web_dir();
    let app = fenced_app(&t, web.path()).await;
    for path in ["/auth/callback", "/auth/oidc/acme/callback"] {
        let res = get(
            &app,
            &format!(
                "{path}?code=C1&state=S1&foo=bar&iss=https%3A%2F%2Fidp.example&redirect=https%3A%2F%2Fevil.example"
            ),
        )
        .await;
        assert_eq!(res.status(), StatusCode::FOUND, "{path}");
        let location = res.headers()[header::LOCATION].to_str().unwrap().to_owned();
        let url = url::Url::parse(&location).unwrap();
        assert_eq!(
            format!("{}://{}", url.scheme(), url.host_str().unwrap()),
            SOURCE,
            "{location}"
        );
        assert_eq!(url.path(), "/auth/move/provider-test/callback");
        let pairs: Vec<(String, String)> = url.query_pairs().into_owned().collect();
        assert_eq!(
            pairs,
            vec![
                ("code".to_owned(), "C1".to_owned()),
                ("state".to_owned(), "S1".to_owned())
            ],
            "{location}"
        );
    }
    // No state: nothing to relay.
    assert_eq!(
        get(&app, "/auth/callback?code=C1").await.status(),
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn a_provider_the_target_configures_in_its_file_is_exchanged_by_the_target_with_its_own_credentials()
 {
    let idp = Idp::start().await;
    let t = Target::with(&[
        ("WRAPT__IDENTITY__GOOGLE__CLIENT_ID", CLIENT_ID),
        ("WRAPT__IDENTITY__GOOGLE__CLIENT_SECRET", CLIENT_SECRET),
        ("WRAPT__IDENTITY__GOOGLE__ISSUER_URL", &idp.issuer),
    ])
    .await;
    let connected = t.connect().await;
    let callback = format!("{}/auth/callback", t.origin());
    idp.register(&callback);
    let web = web_dir();
    let app = fenced_app(&t, web.path()).await;
    let seq = MemorySeqStore::default();
    let client = t.client(&connected, &seq);

    // The source registers the test over the authenticated channel (the verifier travels sealed).
    let verifier = "v".repeat(43);
    let state = "state-file-provider";
    let request = wrapt_relocation::checks::provider_test_request(
        &connected.keys.k_wrap,
        "google",
        state,
        &verifier,
    )
    .unwrap();
    let reply = client
        .write(
            "POST",
            &receive_path(&connected.receive_id.to_string(), "/provider-tests"),
            Target::json(&request),
            &[],
        )
        .await
        .unwrap();
    assert!(reply.is_ok(), "{:?}", reply.error_code());

    // The person approves at the provider; the browser comes back to the fenced target.
    let authorize = format!(
        "{}/authorize?redirect_uri={callback}&code_challenge={}",
        idp.issuer,
        challenge(&verifier)
    );
    let code = idp.approve(&authorize).unwrap();
    let res = get(&app, &format!("/auth/callback?code={code}&state={state}")).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert!(body_text(res).await.contains("tested"));
    assert_eq!(idp.token_calls(), 1, "the target exchanged the code itself");
    assert_eq!(idp.token_redirects(), vec![callback.clone()]);

    // The source reads the result, MAC'd.
    let path = receive_path(
        &connected.receive_id.to_string(),
        &format!("/provider-tests/{state}"),
    );
    let result: ProviderTestResultV1 = client.read(&path).await.unwrap().json().unwrap();
    assert_eq!(result.status, "passed");

    // The same state is single use: the replay is not exchanged again.
    let again = get(&app, &format!("/auth/callback?code={code}&state={state}")).await;
    assert_eq!(
        again.status(),
        StatusCode::FOUND,
        "no longer a pending target test: forwarded"
    );
    assert_eq!(idp.token_calls(), 1);

    // A code the provider refuses records `failed`, with a closed sentence.
    let state = "state-refused";
    let request = wrapt_relocation::checks::provider_test_request(
        &connected.keys.k_wrap,
        "google",
        state,
        &verifier,
    )
    .unwrap();
    client
        .write(
            "POST",
            &receive_path(&connected.receive_id.to_string(), "/provider-tests"),
            Target::json(&request),
            &[],
        )
        .await
        .unwrap();
    let res = get(
        &app,
        &format!("/auth/callback?code=not-a-code&state={state}"),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    let path = receive_path(
        &connected.receive_id.to_string(),
        &format!("/provider-tests/{state}"),
    );
    let result: ProviderTestResultV1 = client.read(&path).await.unwrap().json().unwrap();
    assert_eq!(result.status, "failed");
    assert!(result.detail.is_some());
    // The registered verifier never leaves in clear: not in the database.
    let stored: Vec<u8> =
        sqlx::query_scalar("SELECT verifier_sealed FROM relocation.receive_provider_test LIMIT 1")
            .fetch_one(t.t.test.admin())
            .await
            .unwrap();
    assert!(!stored.windows(43).any(|w| w == verifier.as_bytes()));
    // The test of a provider this server does not configure is refused.
    let unknown =
        wrapt_relocation::checks::provider_test_request(&connected.keys.k_wrap, "okta", "s", "v")
            .unwrap();
    let refused = client
        .write(
            "POST",
            &receive_path(&connected.receive_id.to_string(), "/provider-tests"),
            Target::json(&unknown),
            &[],
        )
        .await
        .unwrap();
    assert_eq!(refused.error_code().as_deref(), Some("unknown_provider"));
}
