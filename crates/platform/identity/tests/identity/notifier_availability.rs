//! OS6j D5: the notifiers are installed once and report whether they are available. Mail
//! switches on and off without a restart: `/auth/options`, the reset flow and the emailed
//! sign-up path follow `available()`. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use axum::body::Body;
use futures_core::future::BoxFuture;
use http::{Method, Request};
use serde_json::{Value, json};
use support::password::{MAYA_EMAIL, ORIGIN, client, password_env};
use support::web::{get, send};
use wrapt_identity::password::{PasswordResetNotifier, ResetNotice};
use wrapt_identity::{SignupNotice, SignupNotifier};

/// A notifier whose availability a test flips.
#[derive(Default)]
struct Toggle {
    on: AtomicBool,
    resets: Mutex<u32>,
}

impl Toggle {
    fn set(&self, on: bool) {
        self.on.store(on, Ordering::SeqCst);
    }
}

impl PasswordResetNotifier for Toggle {
    fn available(&self) -> bool {
        self.on.load(Ordering::SeqCst)
    }
    fn notify<'a>(&'a self, _: &'a ResetNotice) -> BoxFuture<'a, ()> {
        *self.resets.lock().unwrap() += 1;
        Box::pin(async {})
    }
}

impl SignupNotifier for Toggle {
    fn available(&self) -> bool {
        self.on.load(Ordering::SeqCst)
    }
    fn notify<'a>(&'a self, _: &'a SignupNotice) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

fn request_reset(email: &str) -> Request<Body> {
    let mut req = Request::builder()
        .method(Method::POST)
        .uri("/auth/password/reset-request")
        .header(http::header::CONTENT_TYPE, "application/json")
        .header(http::header::ORIGIN, ORIGIN)
        .body(Body::from(json!({"email": email}).to_string()))
        .unwrap();
    req.extensions_mut().insert(client(3));
    req
}

async fn options(router: &axum::Router) -> Value {
    let r = send(router, get("/auth/options", None)).await;
    serde_json::from_str(&r.body).unwrap()
}

#[tokio::test]
async fn an_unavailable_notifier_is_mail_off_and_flipping_it_needs_no_restart() {
    let (f, router) = password_env().await;
    let toggle = Arc::new(Toggle::default());
    f.identity.set_password_reset_notifier(toggle.clone());
    f.identity.set_signup_notifier(toggle.clone());

    // Unavailable: mail is off, a reset request answers as usual and sends nothing.
    assert_eq!(options(&router).await["mail"], false);
    let off = send(&router, request_reset(MAYA_EMAIL)).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(*toggle.resets.lock().unwrap(), 0, "nothing was sent");

    // Available: mail is on and the same request now delivers.
    toggle.set(true);
    assert_eq!(options(&router).await["mail"], true);
    let on = send(&router, request_reset(MAYA_EMAIL)).await;
    for _ in 0..200 {
        if *toggle.resets.lock().unwrap() > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(*toggle.resets.lock().unwrap(), 1);
    assert_eq!((off.status, off.body.len()), (on.status, on.body.len()));

    // And off again.
    toggle.set(false);
    assert_eq!(options(&router).await["mail"], false);
}
