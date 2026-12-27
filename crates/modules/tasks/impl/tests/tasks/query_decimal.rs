//! Decimal custom values use exact numeric filters and keyset ordering.
use crate::support::{
    http::Api,
    query::{create, keys, ok},
};
use serde_json::{Value, json};

#[tokio::test]
async fn expected_effect_filters_dsl_and_numeric_cursor_sort_handle_missing_and_non_numbers() {
    let app = Api::new().await;
    let numbers = [-100.0, -0.5, 0.0, 0.1, 0.25, 2.675, 999.999, 1000.0];
    let mut tasks = Vec::new();
    for (i, n) in numbers.into_iter().enumerate() {
        tasks.push(
            create(
                &app,
                json!({"title":format!("Effect {i}"),"type":"ab","custom":{"expected_effect":n}}),
            )
            .await,
        );
    }
    let absent = create(&app, json!({"title":"Effect missing","type":"ab"})).await;
    let invalid = create(&app, json!({"title":"Effect invalid","type":"ab"})).await;
    sqlx::query("UPDATE tasks.task SET custom=jsonb_build_object('expected_effect','fictional non-number') WHERE id=$1")
        .bind(invalid.id.as_uuid()).execute(app.fx.test.admin()).await.unwrap();
    for (op, value, indices) in [
        ("eq", json!(0.25), vec![4]),
        ("eq", json!(-100), vec![0]),
        ("lt", json!(0.1), vec![0, 1, 2]),
        ("gte", json!(0.25), vec![4, 5, 6, 7]),
        ("between", json!([-0.5, 2.675]), vec![1, 2, 3, 4, 5]),
    ] {
        let body = ok(&app, "tok-ann", json!({"filter":{"field":"custom.expected_effect","op":op,"value":value},"sort":[{"field":"custom.expected_effect"}]})).await;
        assert_eq!(
            keys(&body),
            indices
                .into_iter()
                .map(|i| tasks[i].key.clone())
                .collect::<Vec<_>>(),
            "{op} {value}"
        );
    }
    let body = ok(&app, "tok-ann", json!({"filter":{"field":"custom.expected_effect","op":"is_null"},"sort":[{"field":"title"}]})).await;
    assert_eq!(keys(&body), [invalid.key.clone(), absent.key.clone()]);
    let dsl = app
        .list(
            "tok-ann",
            "q=custom.expected_effect%3E%3D0.25&sort=custom.expected_effect",
        )
        .await;
    assert_eq!(dsl.status, 200, "{}", dsl.body);
    assert_eq!(
        keys(&dsl.body),
        tasks[4..].iter().map(|t| t.key.clone()).collect::<Vec<_>>()
    );
    for dir in ["asc", "desc"] {
        let mut expected = tasks.iter().map(|t| t.key.clone()).collect::<Vec<_>>();
        if dir == "desc" {
            expected.reverse();
        }
        let mut nulls = [&absent, &invalid];
        nulls.sort_by_key(|t| t.id.as_uuid());
        let nulls = nulls.into_iter().map(|t| t.key.clone()).collect::<Vec<_>>();
        if dir == "asc" {
            expected.extend(nulls);
        } else {
            expected.splice(0..0, nulls);
        }
        let mut request = json!({"sort":[{"field":"custom.expected_effect","dir":dir}],"limit":2});
        let mut actual = Vec::new();
        loop {
            let body = ok(&app, "tok-ann", request.clone()).await;
            assert!(!keys(&body).is_empty(), "cursor must progress");
            actual.extend(keys(&body));
            assert!(actual.len() <= 10, "no repeated rows");
            if body["next_cursor"] == Value::Null {
                break;
            }
            request["cursor"] = body["next_cursor"].clone();
        }
        assert_eq!(actual, expected, "{dir}");
    }
}
