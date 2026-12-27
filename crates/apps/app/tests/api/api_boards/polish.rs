//! Shortcut overrides and viewer history through the assembled app (plan BD7c1).

use serde_json::json;

use crate::api_boards::client::{Api, BOARDS, Browser};

const SHORTCUTS: &str = "/api/v1/boards/shortcuts";

fn stranger() -> Browser {
    Browser {
        cookie: String::new(),
        csrf: String::new(),
    }
}

#[tokio::test]
async fn shortcuts_round_trip_replace_and_stay_per_person() {
    let api = Api::new().await;
    let empty = api
        .call(&api.tom, "GET", SHORTCUTS, SHORTCUTS, &[], None)
        .await;
    assert_eq!(empty.status, 200, "{}", empty.show());
    assert_eq!(empty.body, json!({"bindings": {}}));

    let set = api
        .call(
            &api.tom,
            "PATCH",
            SHORTCUTS,
            SHORTCUTS,
            &[],
            Some(json!({"bindings": {"select": "w", "undo": "mod+u"}})),
        )
        .await;
    assert_eq!(set.status, 200, "{}", set.show());
    assert_eq!(set.body["bindings"]["undo"], "mod+u");

    // The next PATCH replaces the whole map.
    let replaced = api
        .call(
            &api.tom,
            "PATCH",
            SHORTCUTS,
            SHORTCUTS,
            &[],
            Some(json!({"bindings": {"hand": "g"}})),
        )
        .await;
    assert_eq!(replaced.status, 200, "{}", replaced.show());
    let read = api
        .call(&api.tom, "GET", SHORTCUTS, SHORTCUTS, &[], None)
        .await;
    assert_eq!(read.body, json!({"bindings": {"hand": "g"}}));

    let ann = api
        .call(&api.ann, "GET", SHORTCUTS, SHORTCUTS, &[], None)
        .await;
    assert_eq!(ann.body, json!({"bindings": {}}));

    let reset = api
        .call(
            &api.tom,
            "PATCH",
            SHORTCUTS,
            SHORTCUTS,
            &[],
            Some(json!({"bindings": {}})),
        )
        .await;
    assert_eq!(reset.status, 200, "{}", reset.show());
    let after = api
        .call(&api.tom, "GET", SHORTCUTS, SHORTCUTS, &[], None)
        .await;
    assert_eq!(after.body, json!({"bindings": {}}));
}

#[tokio::test]
async fn bad_shortcut_bodies_are_refused_and_anonymous_callers_get_401() {
    let api = Api::new().await;
    let bad_chord = api
        .call(
            &api.tom,
            "PATCH",
            SHORTCUTS,
            SHORTCUTS,
            &[],
            Some(json!({"bindings": {"select": "mod+"}})),
        )
        .await;
    assert_eq!(
        (bad_chord.status, bad_chord.code()),
        (422, "validation_failed")
    );
    assert_eq!(bad_chord.body["errors"][0]["pointer"], "/bindings/select");
    let big: serde_json::Map<String, serde_json::Value> =
        (0..65).map(|n| (format!("b{n}"), json!("v"))).collect();
    let too_many = api
        .call(
            &api.tom,
            "PATCH",
            SHORTCUTS,
            SHORTCUTS,
            &[],
            Some(json!({ "bindings": big })),
        )
        .await;
    assert_eq!(too_many.status, 422, "{}", too_many.show());
    let unknown = api
        .call(
            &api.tom,
            "PATCH",
            SHORTCUTS,
            SHORTCUTS,
            &[],
            Some(json!({"bindings": {}, "extra": 1})),
        )
        .await;
    assert_eq!(unknown.status, 400, "{}", unknown.show());

    let nobody = stranger();
    let read = api
        .call(&nobody, "GET", SHORTCUTS, SHORTCUTS, &[], None)
        .await;
    assert_eq!(read.status, 401, "{}", read.show());
    let write = api
        .call(
            &nobody,
            "PATCH",
            SHORTCUTS,
            SHORTCUTS,
            &[],
            Some(json!({"bindings": {}})),
        )
        .await;
    assert!(
        write.status == 401 || write.status == 403,
        "{}",
        write.show()
    );
}

#[tokio::test]
async fn viewer_history_is_empty_without_sessions_and_follows_board_access() {
    let api = Api::new().await;
    let board = api
        .create(
            &api.tom,
            json!({"title": "History", "visibility": "restricted"}),
        )
        .await;
    assert_eq!(board.status, 201, "{}", board.show());
    let key = board.body["key"].as_str().unwrap().to_owned();
    let template = "/api/v1/boards/{key}/viewers/history";
    let uri = format!("{BOARDS}/{key}/viewers/history");
    let day = api.call(&api.tom, "GET", template, &uri, &[], None).await;
    assert_eq!(day.status, 200, "{}", day.show());
    assert_eq!(day.body["range"], "day");
    assert_eq!(day.body["step_seconds"], 900);
    assert_eq!(day.body["items"], json!([]));
    let week_uri = format!("{uri}?range=week");
    let week = api
        .call(&api.tom, "GET", template, &week_uri, &[], None)
        .await;
    assert_eq!(week.status, 200, "{}", week.show());
    assert_eq!(week.body["range"], "week");
    let bad_uri = format!("{uri}?range=year");
    let bad = api
        .call(&api.tom, "GET", template, &bad_uri, &[], None)
        .await;
    assert_eq!(bad.status, 400, "{}", bad.show());
    // Not shared with Ann: the board does not exist for her.
    let hidden = api.call(&api.ann, "GET", template, &uri, &[], None).await;
    assert_eq!((hidden.status, hidden.code()), (404, "not_found"));
}
