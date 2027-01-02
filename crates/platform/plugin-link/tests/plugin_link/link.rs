//! Requests over a real socket: only the holder of the key gets through, in both directions.

use std::sync::Arc;

use axum::Router;
use axum::middleware::from_fn_with_state;
use axum::response::IntoResponse as _;
use axum::routing::{get, post};
use http::{HeaderValue, Method, StatusCode, header};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use wrapt_core::Ctx;
use wrapt_core::time::{Clock, SystemClock};
use wrapt_plugin_link::server::refuse;
use wrapt_plugin_link::sign::{ANSWER, CALLER};
use wrapt_plugin_link::{
    Answer, Call, Caller, CallerOf, Guard, IdempotencyKey, Link, LinkError, MAX_BODY, Opened,
    Sealer, Side, SocketDir, StartKey, socket,
};

/// Speaks another protocol with who asks for it: it answers every byte in capitals.
async fn upper(mut request: axum::extract::Request) -> axum::response::Response {
    if !request.headers().contains_key(header::UPGRADE) {
        return refuse(StatusCode::UPGRADE_REQUIRED, "upgrade_required", "");
    }
    tokio::spawn(async move {
        let io = hyper::upgrade::on(&mut request).await.unwrap();
        let (mut from, mut to) = tokio::io::split(hyper_util::rt::TokioIo::new(io));
        let mut some = [0; 64];
        while let Ok(n @ 1..) = from.read(&mut some).await {
            some[..n].make_ascii_uppercase();
            to.write_all(&some[..n]).await.unwrap();
        }
        to.shutdown().await.unwrap();
    });
    let headers = [(header::CONNECTION, "upgrade"), (header::UPGRADE, "upper")];
    (StatusCode::SWITCHING_PROTOCOLS, headers).into_response()
}

fn ask_for_upper(call: &mut Call<'_>) {
    for (name, value) in [(header::CONNECTION, "upgrade"), (header::UPGRADE, "upper")] {
        call.headers.insert(name, HeaderValue::from_static(value));
    }
}

struct Plugin {
    dir: SocketDir,
    key: StartKey,
    sealer: Sealer,
    clock: Arc<dyn Clock>,
}

impl Plugin {
    /// A plugin that answers who calls it and with which key.
    fn start() -> Self {
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let dir = SocketDir::create(&std::env::temp_dir()).unwrap();
        let key = StartKey::generate();
        let router = Router::new()
            .route(
                "/who",
                get(|who: CallerOf| async move { format!("{:?}", who.caller.actor) }),
            )
            .route(
                "/echo",
                post(
                    |IdempotencyKey(key): IdempotencyKey, body: String| async move {
                        format!("{}:{body}", key.unwrap_or_default())
                    },
                ),
            )
            .route(
                "/newer",
                get(|| async { r#"{"version": "1.2.3", "added_later": true}"# }),
            )
            .route("/big", get(|| async { vec![b'x'; MAX_BODY + 1] }))
            .route(
                "/slow",
                get(|| async { tokio::time::sleep(std::time::Duration::from_secs(60)).await }),
            )
            .route("/upper", get(upper))
            .layer(from_fn_with_state(
                Guard::of_plugin(key.clone(), "counters", clock.clone()),
                Guard::check,
            ));
        let listener = socket::listen(&dir.plugin()).unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await });
        Self {
            dir,
            key,
            sealer: Sealer::new("counters"),
            clock,
        }
    }

    fn link(&self, key: StartKey, side: Side) -> Link {
        Link::new(self.dir.plugin(), key, side, self.clock.clone())
    }
}

#[tokio::test]
async fn a_signed_request_gets_through_with_its_caller() {
    let plugin = Plugin::start();
    let link = plugin.link(plugin.key.clone(), Side::Wrapt);
    let caller = Caller::of(&Ctx::system("nightly", plugin.clock.clone()));
    let sealed = plugin.sealer.seal(&caller, plugin.clock.now());
    let answer = link
        .send(Call::new(Method::GET, "/who").caller(Some(&sealed)))
        .await
        .unwrap();
    assert_eq!(answer.status, StatusCode::OK);
    assert!(String::from_utf8_lossy(&answer.body).contains("nightly"));

    let mut call = Call::new(Method::POST, "/echo").idempotency("k1");
    call.body = "hello".into();
    assert_eq!(link.send(call).await.unwrap().body, "k1:hello");

    let refused = link.json::<()>(Call::new(Method::GET, "/who")).await;
    assert!(
        matches!(&refused, Err(LinkError::Refused { code, .. }) if code == "caller_missing"),
        "{refused:?}"
    );
}

#[tokio::test]
async fn a_connection_carries_bytes_both_ways_once_the_plugin_has_agreed() {
    let plugin = Plugin::start();
    let link = plugin.link(plugin.key.clone(), Side::Wrapt);
    let mut call = Call::new(Method::GET, "/upper");
    ask_for_upper(&mut call);
    let Opened::Agreed { headers, mut pipe } = link.open(call.clone()).await.unwrap() else {
        panic!("the plugin agrees");
    };
    assert_eq!(headers[header::UPGRADE], "upper");
    assert!(!headers.contains_key(ANSWER));
    // More than one body may have: nothing is kept.
    for _ in 0..=MAX_BODY / (1 << 20) {
        let (mut from, mut to) = tokio::io::split(&mut pipe);
        let sent = vec![b'x'; 1 << 20];
        let mut back = vec![0; 1 << 20];
        let (sent, back_came) = tokio::join!(to.write_all(&sent), from.read_exact(&mut back));
        sent.unwrap();
        back_came.unwrap();
        assert!(back.iter().all(|b| *b == b'X'));
    }
    // The end of one side reaches the other.
    pipe.shutdown().await.unwrap();
    assert_eq!(pipe.read(&mut [0; 8]).await.unwrap(), 0);

    // An answer that is no agreement arrives like any other.
    let refused = link.open(Call::new(Method::GET, "/upper")).await.unwrap();
    assert!(matches!(&refused, Opened::Answered(a) if a.status == StatusCode::UPGRADE_REQUIRED));
    // Without the key there is neither.
    let stranger = plugin.link(StartKey::generate(), Side::Wrapt);
    assert_eq!(stranger.open(call).await.unwrap_err(), LinkError::NotSigned);
}

/// An error of the link is logged, and what the other side wrote may name people.
#[test]
fn an_error_says_nothing_that_the_other_side_wrote() {
    #[derive(Debug, serde::Deserialize)]
    struct Count {
        #[expect(dead_code, reason = "only read")]
        count: u32,
    }
    let answer = |status: u16, body: &'static str| Answer {
        status: StatusCode::from_u16(status).unwrap(),
        headers: http::HeaderMap::new(),
        body: body.into(),
    };
    for (answer, text) in [
        (
            answer(422, r#"{"code": "Ann Example", "detail": "Ann Example"}"#),
            "the other side answered 422",
        ),
        (
            answer(200, r#"{"count": "Ann Example"}"#),
            "the answer cannot be read: it is not of the expected form",
        ),
        (
            answer(200, "{\"count\":\nAnn Example}"),
            "the answer cannot be read: it is not JSON, line 2, column 1",
        ),
        (
            answer(200, r#"{"count": "Ann Example"#),
            "the answer cannot be read: it ends too early, line 1, column 22",
        ),
    ] {
        let error = answer.json::<Count>().unwrap_err();
        assert_eq!(error.to_string(), text);
        assert_eq!(format!("{error:?}"), format!("LinkError({text})"));
    }
}

/// The two sides may have different versions, and a type that is strict for people is not strict here.
#[tokio::test]
async fn a_field_that_only_the_newer_side_knows_is_left_out() {
    #[derive(Debug, PartialEq, serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Strict {
        version: String,
    }
    let plugin = Plugin::start();
    let link = plugin.link(plugin.key.clone(), Side::Wrapt);
    let sealed = {
        let caller = Caller::of(&Ctx::system("nightly", plugin.clock.clone()));
        plugin.sealer.seal(&caller, plugin.clock.now())
    };
    let call = Call::new(Method::GET, "/newer").caller(Some(&sealed));
    let version = "1.2.3".to_owned();
    assert_eq!(link.json(call).await, Ok(Strict { version }));
}

#[tokio::test]
async fn another_program_cannot_speak_for_wrapt() {
    let plugin = Plugin::start();
    // It found the socket but not the key.
    let stranger = plugin.link(StartKey::generate(), Side::Wrapt);
    assert_eq!(
        stranger
            .send(Call::new(Method::GET, "/who"))
            .await
            .unwrap_err(),
        LinkError::NotSigned
    );
    // A request of the plugin itself, sent back to it.
    let reflected = plugin.link(plugin.key.clone(), Side::Plugin);
    assert_eq!(
        reflected
            .send(Call::new(Method::GET, "/who"))
            .await
            .unwrap_err(),
        LinkError::NotSigned
    );
    // Plain HTTP without any signature: the answer says no, and nothing else.
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let mut stream = tokio::net::UnixStream::connect(plugin.dir.plugin())
        .await
        .unwrap();
    stream
        .write_all(
            b"POST /echo HTTP/1.1\r\nhost: x\r\ncontent-length: 2\r\nconnection: close\r\n\r\nhi",
        )
        .await
        .unwrap();
    let mut text = String::new();
    stream.read_to_string(&mut text).await.unwrap();
    assert!(text.starts_with("HTTP/1.1 401"), "{text}");
    assert!(
        !text.contains("hi\r\n") && !text.contains("x-wrapt-answer"),
        "{text}"
    );
}

#[tokio::test]
async fn another_program_cannot_speak_for_the_plugin() {
    let dir = SocketDir::create(&std::env::temp_dir()).unwrap();
    let listener = socket::listen(&dir.plugin()).unwrap();
    // It answers everything with 200, or agrees to another protocol, but cannot sign.
    let router = Router::new()
        .route("/upper", get(upper))
        .fallback(|| async { "ok" });
    tokio::spawn(async move { axum::serve(listener, router).await });
    let link = Link::new(
        dir.plugin(),
        StartKey::generate(),
        Side::Wrapt,
        Arc::new(SystemClock),
    );
    assert_eq!(
        link.send(Call::new(Method::GET, "/who")).await.unwrap_err(),
        LinkError::NotSigned
    );
    let mut call = Call::new(Method::GET, "/upper");
    ask_for_upper(&mut call);
    assert_eq!(link.open(call).await.unwrap_err(), LinkError::NotSigned);
}

#[tokio::test]
async fn a_changed_caller_is_refused() {
    let plugin = Plugin::start();
    let link = plugin.link(plugin.key.clone(), Side::Wrapt);
    let mut call = Call::new(Method::GET, "/who");
    // The header of a caller is always the signed one, never one that slipped in with the rest.
    call.headers.insert(CALLER, "forged".parse().unwrap());
    let refused = link.json::<()>(call).await;
    assert!(
        matches!(&refused, Err(LinkError::Refused { code, .. }) if code == "caller_missing"),
        "{refused:?}"
    );
    let refused = link
        .json::<()>(Call::new(Method::GET, "/who").caller(Some("forged.tag")))
        .await;
    assert!(
        matches!(&refused, Err(LinkError::Refused { code, .. }) if code == "caller_refused"),
        "{refused:?}"
    );
}

/// The plugin holds the key of its start, so its requests are signed. That proves which program
/// asks and nothing about a person: a caller it made or changed itself is refused.
#[tokio::test]
async fn a_plugin_cannot_make_or_change_a_caller() {
    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let dir = SocketDir::create(&std::env::temp_dir()).unwrap();
    let key = StartKey::generate();
    let sealer = Sealer::new("counters");
    let router = Router::new()
        .route(
            "/who",
            get(|who: CallerOf| async move { format!("{:?}", who.caller.actor) }),
        )
        .layer(from_fn_with_state(
            Guard::of_wrapt(key.clone(), sealer.clone(), clock.clone()),
            Guard::check,
        ));
    let listener = socket::listen(&dir.core()).unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await });
    let plugin = Link::new(dir.core(), key, Side::Plugin, clock.clone());
    let ask = async |text: &str| {
        plugin
            .send(Call::new(Method::GET, "/who").caller(Some(text)))
            .await
            .unwrap()
    };

    let caller = Caller::of(&Ctx::system("nightly", clock.clone()));
    let given = sealer.seal(&caller, clock.now());
    assert_eq!(ask(&given).await.status, StatusCode::OK);

    let made = Sealer::new("counters").seal(&caller, clock.now());
    let (body, tag) = given.split_once('.').unwrap();
    let body = String::from_utf8(URL_SAFE_NO_PAD.decode(body).unwrap()).unwrap();
    let body = body.replace("nightly", "somebody");
    let changed = format!("{}.{tag}", URL_SAFE_NO_PAD.encode(body));
    for text in [made, changed] {
        let answer = ask(&text).await;
        assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
        assert!(
            matches!(
                answer.json::<()>(),
                Err(LinkError::Refused { code, .. }) if code == "caller_refused"
            ),
            "{text}"
        );
    }
}

#[tokio::test]
async fn size_and_time_are_limited() {
    let plugin = Plugin::start();
    let link = plugin.link(plugin.key.clone(), Side::Wrapt);
    let mut call = Call::new(Method::POST, "/echo");
    call.body = vec![b'x'; MAX_BODY + 1].into();
    assert_eq!(link.send(call).await.unwrap_err(), LinkError::TooLarge);
    assert_eq!(
        link.send(Call::new(Method::GET, "/big")).await.unwrap_err(),
        LinkError::TooLarge
    );
    // A call can allow its answer more, and that is a limit too.
    let big = |most| link.send(Call::new(Method::GET, "/big").max_answer(most));
    assert_eq!(big(MAX_BODY + 1).await.unwrap().body.len(), MAX_BODY + 1);
    assert_eq!(big(MAX_BODY).await.unwrap_err(), LinkError::TooLarge);
    let short = std::time::Duration::from_millis(50);
    assert_eq!(
        link.send(Call::new(Method::GET, "/slow").timeout(short))
            .await
            .unwrap_err(),
        LinkError::Timeout(short)
    );
    drop(plugin);
    let gone = link.send(Call::new(Method::GET, "/who")).await.unwrap_err();
    assert!(gone.is_passing(), "{gone:?}");
}
