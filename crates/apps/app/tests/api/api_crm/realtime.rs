//! CRM realtime over a real socket (CC4 H3): a `:move` reaches a `collection:deals` subscriber
//! as a `change` frame for the deal. (The CRM does not yet echo the request's `Idempotency-Key`
//! as `client_key`; the plan does not ask for it.)
use crate::support::{
    APP_ORIGIN, raw,
    realtime::{Ws, app, free_addr, login, maintenance, serving},
};
use serde_json::json;
use std::time::Duration;

#[tokio::test]
async fn a_move_reaches_a_deals_subscriber() {
    let listen = free_addr();
    let t = app(&[("WRAPT__SERVER__LISTEN", &listen.to_string())]).await;
    let (cookie, csrf) = login(&t).await;
    serving(&t, listen, true, Duration::from_secs(2), |_| async {
        let post = |path: &'static str, key: &'static str, body: String| {
            let cookie = cookie.clone();
            let csrf = csrf.clone();
            async move {
                raw(
                    listen,
                    "POST",
                    path,
                    &[
                        ("Cookie", &cookie),
                        ("Origin", APP_ORIGIN),
                        ("X-CSRF-Token", &csrf),
                        ("Content-Type", "application/json"),
                        ("Idempotency-Key", key),
                    ],
                    &body,
                )
                .await
            }
        };
        let mut ws = Ws::connect(listen, Some(APP_ORIGIN), Some(&cookie))
            .await
            .expect("the upgrade succeeds");
        let welcome = ws.hello(&[("s1", "collection:deals")]).await;
        assert_eq!(welcome["t"], "welcome", "{welcome}");
        maintenance(&mut ws, false, None).await;

        let created = post(
            "/api/v1/companies",
            "idem-crm-rt-0001",
            json!({"name": "Kestrel Robotics", "deal": {}}).to_string(),
        )
        .await;
        assert_eq!(created.status, 201, "{}", created.body);

        let key = "idem-crm-rt-0002";
        let moved = post(
            "/api/v1/deals/D-1:move",
            key,
            json!({"stage": "demo"}).to_string(),
        )
        .await;
        assert_eq!(moved.status, 200, "{}", moved.body);
        let change = ws
            .until(Duration::from_secs(10), |f| {
                f["t"] == "change" && f["ref"] == "D-1" && f["event_type"] == "crm.deal.updated"
            })
            .await;
        assert_eq!(change["subs"], json!(["s1"]), "{change}");
    })
    .await;
}
