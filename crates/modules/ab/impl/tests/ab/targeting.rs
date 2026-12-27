//! A11: the condition language, audiences, attributes, layers and SDK clients (ABT-FR-13;
//! plan D9; ADR-0071 sections 3 and 4).

use serde_json::{Value, json};
use wrapt_ab_api::{
    AbError, AttributeType, CreateAttribute, CreateAudience, CreateLayer, CreateSdkClient,
    FlagType, LayerSlot, ListSdkClients, SdkClientKind, UpdateExperiment,
};

use crate::flags::{force, make_flag, new_flag, rules};
use crate::registry::errors;
use crate::support::{Fx, admin, member, user};

/// `(pointer, code)` of a rule condition set on a staging rule.
async fn rule_errors(fx: &Fx, flag: &str, condition: Value) -> Vec<(String, String)> {
    let mut rule = force(json!(true));
    rule.condition = Some(condition);
    match fx
        .flags
        .set_flag_rules(&fx.cx(member(1)), flag, "staging", rules(vec![rule]), None)
        .await
    {
        Ok(_) => Vec::new(),
        Err(e) => errors(e).into_iter().map(|f| (f.pointer, f.code)).collect(),
    }
}

fn one(pointer: &str, code: &str) -> Vec<(String, String)> {
    vec![(pointer.to_owned(), code.to_owned())]
}

#[tokio::test]
async fn conditions_are_validated_with_json_pointers() {
    let fx = Fx::new().await;
    let flag = make_flag(&fx, "targeted", FlagType::Boolean, json!(false)).await;
    let k = flag.key.as_str();

    // Valid shapes pass.
    for ok in [
        json!({}),
        json!({"country": "DE"}),
        json!({"country": {"$in": ["DE", "AT"]}, "returning": true}),
        json!({"$or": [{"app_version": {"$vgte": "2.4.0"}}, {"account_age_days": {"$gt": 30}}]}),
        json!({"$not": {"plan": {"$eq": "free"}}}),
        json!({"path": {"$regex": "^/pricing"}}),
        json!({"plan": {"$exists": true}}),
        json!({"$and": [{"device": {"$ne": "bot"}}, {"$nor": [{"browser": "ie"}]}]}),
    ] {
        assert_eq!(rule_errors(&fx, k, ok.clone()).await, Vec::new(), "{ok}");
    }

    assert_eq!(
        rule_errors(&fx, k, json!({"country": {"$bogus": 1}})).await,
        one("/rules/0/condition/country/$bogus", "unknown_operator")
    );
    assert_eq!(
        rule_errors(&fx, k, json!({"$xor": []})).await,
        one("/rules/0/condition/$xor", "unknown_operator")
    );
    assert_eq!(
        rule_errors(&fx, k, json!({"path": {"$regex": "("}})).await,
        one("/rules/0/condition/path/$regex", "invalid_regex")
    );
    assert_eq!(
        rule_errors(&fx, k, json!({"path": {"$regex": "(a{500}){500}"}})).await,
        one("/rules/0/condition/path/$regex", "invalid_regex"),
        "a regex over the size limit is refused"
    );
    assert_eq!(
        rule_errors(&fx, k, json!({"favourite_colour": "red"})).await,
        one("/rules/0/condition/favourite_colour", "unknown_attribute")
    );
    assert_eq!(
        rule_errors(&fx, k, json!({"account_age_days": "old"})).await,
        one("/rules/0/condition/account_age_days", "type_mismatch")
    );
    assert_eq!(
        rule_errors(&fx, k, json!({"country": {"$in": ["DE", 3]}})).await,
        one("/rules/0/condition/country/$in/1", "type_mismatch")
    );
    assert_eq!(
        rule_errors(&fx, k, json!({"returning": {"$gt": 1}})).await,
        one("/rules/0/condition/returning/$gt", "type_mismatch")
    );
    assert_eq!(
        rule_errors(&fx, k, json!({"$and": {"country": "DE"}})).await,
        one("/rules/0/condition/$and", "type_mismatch")
    );
    assert_eq!(
        rule_errors(&fx, k, json!({"$or": [{"country": "DE"}, {"nope": 1}]})).await,
        one("/rules/0/condition/$or/1/nope", "unknown_attribute")
    );
    assert_eq!(
        rule_errors(&fx, k, json!("DE")).await,
        one("/rules/0/condition", "type_mismatch")
    );
    // Attribute names with a slash are escaped in the pointer.
    assert_eq!(
        rule_errors(&fx, k, json!({"a/b": 1})).await,
        one("/rules/0/condition/a~1b", "unknown_attribute")
    );
}

#[tokio::test]
async fn audiences_are_saved_per_property_and_validated() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let made = fx
        .flags
        .create_audience(
            &cx,
            CreateAudience {
                name: "German visitors".into(),
                property: "web-app".into(),
                condition: json!({"country": "DE"}),
            },
        )
        .await
        .unwrap();
    assert_eq!(made.property, "web-app");
    let list = fx.flags.list_audiences(&cx, Some("web-app")).await.unwrap();
    assert_eq!(list.items.len(), 1);
    assert_eq!(list.items[0].condition, json!({"country": "DE"}));

    let dup = fx
        .flags
        .create_audience(
            &cx,
            CreateAudience {
                name: "German visitors".into(),
                property: "web-app".into(),
                condition: json!({}),
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(dup, AbError::Conflict { .. }));
    let bad = fx
        .flags
        .create_audience(
            &cx,
            CreateAudience {
                name: "Bad".into(),
                property: "web-app".into(),
                condition: json!({"country": {"$wat": 1}}),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(errors(bad)[0].pointer, "/condition/country/$wat");
    let nowhere = fx
        .flags
        .create_audience(
            &cx,
            CreateAudience {
                name: "X".into(),
                property: "mars".into(),
                condition: json!({}),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(errors(nowhere)[0].pointer, "/property");
    let unnamed = fx
        .flags
        .create_audience(
            &cx,
            CreateAudience {
                name: " ".into(),
                property: "web-app".into(),
                condition: json!({}),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(errors(unnamed)[0].pointer, "/name");
}

#[tokio::test]
async fn the_catalogue_has_built_ins_and_custom_attributes_per_property() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let built_in = fx.flags.list_attributes(&cx, "web-app").await.unwrap();
    let names: Vec<_> = built_in.items.iter().map(|a| a.name.as_str()).collect();
    for expected in [
        "property",
        "path",
        "url",
        "country",
        "device",
        "browser",
        "utm_source",
        "utm_medium",
        "utm_campaign",
        "returning",
        "plan",
        "account_age_days",
        "app_version",
        "visitor_id",
        "user_id",
        "account_id",
    ] {
        assert!(names.contains(&expected), "{expected}");
    }
    let age = built_in
        .items
        .iter()
        .find(|a| a.name == "account_age_days")
        .unwrap();
    assert_eq!(age.attribute_type, AttributeType::Number);

    let made = fx
        .flags
        .create_attribute(
            &cx,
            CreateAttribute {
                property: "web-app".into(),
                name: "seats".into(),
                attribute_type: AttributeType::Number,
                pii: false,
            },
        )
        .await
        .unwrap();
    assert_eq!(made.name, "seats");
    for (name, ty) in [
        ("Seats", AttributeType::Number),
        ("country", AttributeType::String),
        ("seats", AttributeType::Number),
    ] {
        let e = fx
            .flags
            .create_attribute(
                &cx,
                CreateAttribute {
                    property: "web-app".into(),
                    name: name.into(),
                    attribute_type: ty,
                    pii: false,
                },
            )
            .await
            .unwrap_err();
        match name {
            "Seats" => assert_eq!(errors(e)[0].pointer, "/name"),
            _ => assert!(matches!(e, AbError::Conflict { .. }), "{name}"),
        }
    }
    // The custom attribute is usable in an audience's condition.
    fx.flags
        .create_audience(
            &cx,
            CreateAudience {
                name: "Big teams".into(),
                property: "web-app".into(),
                condition: json!({"seats": {"$gte": 10}}),
            },
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn a_pii_attribute_is_server_only_and_equality_only() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    fx.flags
        .create_attribute(
            &cx,
            CreateAttribute {
                property: "web-app".into(),
                name: "email_hash".into(),
                attribute_type: AttributeType::String,
                pii: true,
            },
        )
        .await
        .unwrap();
    let server = make_flag(&fx, "server-flag", FlagType::Boolean, json!(false)).await;
    let mut browser = new_flag("browser-flag", FlagType::Boolean, json!(false));
    browser.browser_visible = true;
    let browser = fx.flags.create_flag(&cx, browser).await.unwrap();

    // Server payloads: equality and membership.
    assert_eq!(
        rule_errors(&fx, &server.key, json!({"email_hash": "9f2c"})).await,
        Vec::new()
    );
    assert_eq!(
        rule_errors(&fx, &server.key, json!({"email_hash": {"$in": ["9f2c"]}})).await,
        Vec::new()
    );
    assert_eq!(
        rule_errors(&fx, &server.key, json!({"email_hash": {"$regex": "^9"}})).await,
        one("/rules/0/condition/email_hash/$regex", "pii_operator")
    );
    // A browser-visible flag refuses any PII condition.
    assert_eq!(
        rule_errors(&fx, &browser.key, json!({"email_hash": "9f2c"})).await,
        one("/rules/0/condition/email_hash", "pii_in_browser_payload")
    );
    // And a flag with a PII rule cannot become browser-visible.
    let e = fx
        .flags
        .update_flag(
            &cx,
            &server.key,
            wrapt_ab_api::UpdateFlag {
                browser_visible: Some(true),
                ..Default::default()
            },
            None,
        )
        .await;
    // (the permission check comes first for a production-affecting field)
    assert!(matches!(e, Err(AbError::Forbidden)), "{e:?}");
    fx.setting("ab.flag_writers", json!({"*": [user(1)]})).await;
    let e = fx
        .flags
        .update_flag(
            &cx,
            &server.key,
            wrapt_ab_api::UpdateFlag {
                browser_visible: Some(true),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(errors(e)[0].pointer, "/browser_visible");
}

#[tokio::test]
async fn experiment_conditions_are_validated_on_save() {
    let fx = Fx::new().await;
    let key = fx.ready().await;
    let patch = |condition: Value| UpdateExperiment {
        condition: Some(Some(condition)),
        ..Default::default()
    };
    let e = fx
        .service
        .update(
            &fx.cx(member(1)),
            &key,
            patch(json!({"country": {"$bogus": 1}})),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(errors(e)[0].pointer, "/condition/country/$bogus");
    let e = fx
        .service
        .update(&fx.cx(member(1)), &key, patch(json!({"nope": 1})), None)
        .await
        .unwrap_err();
    assert_eq!(errors(e)[0].pointer, "/condition/nope");
    let ok = fx
        .service
        .update(
            &fx.cx(member(1)),
            &key,
            patch(json!({"country": "DE"})),
            None,
        )
        .await
        .unwrap();
    assert_eq!(ok.condition, Some(json!({"country": "DE"})));
    // Creation checks the same rules.
    let task = fx.task("todo").await;
    let mut input = crate::registry::input(&task);
    input.property = Some("web-app".into());
    input.condition = Some(json!({"account_age_days": "x"}));
    let e = fx
        .service
        .create(&fx.cx(member(1)), input)
        .await
        .unwrap_err();
    assert_eq!(errors(e)[0].pointer, "/condition/account_age_days");
}

#[tokio::test]
async fn layer_ranges_are_disjoint() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let layer = fx
        .flags
        .create_layer(
            &cx,
            CreateLayer {
                key: "pricing-page".into(),
                property: "web-app".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(layer.key, "pricing-page");
    assert!(layer.allocations.is_empty());
    assert!(matches!(
        fx.flags
            .create_layer(
                &cx,
                CreateLayer {
                    key: "pricing-page".into(),
                    property: "web-app".into()
                }
            )
            .await
            .unwrap_err(),
        AbError::Conflict { .. }
    ));
    let e = fx
        .flags
        .create_layer(
            &cx,
            CreateLayer {
                key: "Bad Key".into(),
                property: "web-app".into(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(errors(e)[0].pointer, "/key");

    let slot = |start: f64, end: f64| UpdateExperiment {
        layer: Some(Some(LayerSlot {
            layer: "pricing-page".into(),
            start,
            end,
        })),
        ..Default::default()
    };
    let first = fx.ready().await;
    let second = fx.ready().await;
    let got = fx
        .service
        .update(&cx, &first, slot(0.0, 0.5), None)
        .await
        .unwrap();
    assert_eq!(
        got.layer,
        Some(LayerSlot {
            layer: "pricing-page".into(),
            start: 0.0,
            end: 0.5
        })
    );

    for (start, end) in [(0.4, 0.8), (0.0, 0.5), (0.25, 0.3), (0.0, 1.0)] {
        let e = fx
            .service
            .update(&cx, &second, slot(start, end), None)
            .await
            .unwrap_err();
        assert_eq!(errors(e)[0].pointer, "/layer", "[{start}, {end})");
    }
    for (start, end) in [(0.6, 0.4), (-0.1, 0.2), (0.5, 1.5)] {
        let e = fx
            .service
            .update(&cx, &second, slot(start, end), None)
            .await
            .unwrap_err();
        assert!(
            errors(e)[0].pointer.starts_with("/layer"),
            "[{start}, {end})"
        );
    }
    // Adjacent ranges are disjoint; leaving the layer frees the range.
    fx.service
        .update(&cx, &second, slot(0.5, 1.0), None)
        .await
        .unwrap();
    let listed = fx.flags.list_layers(&cx, Some("web-app")).await.unwrap();
    assert_eq!(listed.items[0].allocations.len(), 2);
    fx.service
        .update(
            &cx,
            &first,
            UpdateExperiment {
                layer: Some(None),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(fx.get(&first).await.layer, None);
    fx.service
        .update(&cx, &second, slot(0.0, 1.0), None)
        .await
        .unwrap();

    let e = fx
        .service
        .update(
            &cx,
            &first,
            UpdateExperiment {
                layer: Some(Some(LayerSlot {
                    layer: "nope".into(),
                    start: 0.0,
                    end: 0.1,
                })),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(errors(e)[0].pointer, "/layer/layer");
}

/// Two drafts reserving overlapping ranges in one layer serialize on the layer row.
#[tokio::test]
async fn concurrent_layer_allocations_serialize() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    fx.flags
        .create_layer(
            &cx,
            CreateLayer {
                key: "pricing-page".into(),
                property: "web-app".into(),
            },
        )
        .await
        .unwrap();
    let slot = |start: f64, end: f64| UpdateExperiment {
        layer: Some(Some(LayerSlot {
            layer: "pricing-page".into(),
            start,
            end,
        })),
        ..Default::default()
    };
    let first = fx.ready().await;

    // Another transaction holds the layer row (a mode the foreign key's share lock tolerates): an allocation must wait for it.
    let mut holder = fx.test.admin().begin().await.unwrap();
    sqlx::query("SELECT id FROM experiments.layer WHERE key = 'pricing-page' FOR NO KEY UPDATE")
        .fetch_one(&mut *holder)
        .await
        .unwrap();
    let waiting = tokio::spawn({
        let (service, cx, first) = (fx.service.clone(), cx.clone(), first.clone());
        async move { service.update(&cx, &first, slot(0.0, 0.5), None).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(700)).await;
    assert!(
        !waiting.is_finished(),
        "the allocation must wait for the layer row lock"
    );
    holder.rollback().await.unwrap();
    waiting.await.unwrap().unwrap();

    // Two different drafts racing for overlapping ranges: exactly one wins.
    let third = fx.ready().await;
    let fourth = fx.ready().await;
    let (a, b) = tokio::join!(
        fx.service.update(&cx, &third, slot(0.5, 0.8), None),
        fx.service.update(&cx, &fourth, slot(0.6, 0.9), None),
    );
    let err = match (a, b) {
        (Ok(_), Err(e)) | (Err(e), Ok(_)) => e,
        other => panic!("exactly one allocation succeeds: {other:?}"),
    };
    assert_eq!(errors(err)[0].code, "range_overlap");
}

#[tokio::test]
async fn sdk_client_keys_are_unique_and_revocable() {
    let fx = Fx::new().await;
    let reviewer = fx.cx(admin(4));
    let input = CreateSdkClient {
        property: "web-app".into(),
        environment: "production".into(),
        kind: SdkClientKind::Browser,
    };
    let first = fx
        .flags
        .create_sdk_client(&reviewer, input.clone())
        .await
        .unwrap();
    assert_eq!(first.client_key.len(), 20);
    assert!(first.client_key.starts_with("sdk-"));
    assert!(
        first.client_key[4..]
            .chars()
            .all(|c| matches!(c, '0'..='9' | 'a'..='f'))
    );
    assert_eq!(first.property, "web-app");
    assert!(first.revoked_at.is_none());

    // One active client per property, environment and kind.
    assert!(matches!(
        fx.flags.create_sdk_client(&reviewer, input.clone()).await.unwrap_err(),
        AbError::Conflict { existing: Some(k) } if k == first.client_key
    ));
    let server = fx
        .flags
        .create_sdk_client(
            &reviewer,
            CreateSdkClient {
                kind: SdkClientKind::Server,
                ..input.clone()
            },
        )
        .await
        .unwrap();
    assert_ne!(server.client_key, first.client_key);

    let revoked = fx
        .flags
        .revoke_sdk_client(&reviewer, &first.client_key)
        .await
        .unwrap();
    assert!(revoked.revoked_at.is_some());
    assert!(matches!(
        fx.flags
            .revoke_sdk_client(&reviewer, &first.client_key)
            .await
            .unwrap_err(),
        AbError::Conflict { .. }
    ));
    assert_eq!(
        fx.flags
            .revoke_sdk_client(&reviewer, "sdk-0000000000000000")
            .await
            .unwrap_err(),
        AbError::NotFound
    );
    // A revoked key can be replaced, with a different key.
    let again = fx
        .flags
        .create_sdk_client(&reviewer, input.clone())
        .await
        .unwrap();
    assert_ne!(again.client_key, first.client_key);

    let active = fx
        .flags
        .list_sdk_clients(&reviewer, ListSdkClients::default())
        .await
        .unwrap();
    assert_eq!(active.items.len(), 2);
    let all = fx
        .flags
        .list_sdk_clients(
            &reviewer,
            ListSdkClients {
                include_revoked: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(all.items.len(), 3);

    // Unknown environments and properties are field errors.
    let e = fx
        .flags
        .create_sdk_client(
            &reviewer,
            CreateSdkClient {
                environment: "mars".into(),
                ..input.clone()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(errors(e)[0].pointer, "/environment");
    let e = fx
        .flags
        .create_sdk_client(
            &reviewer,
            CreateSdkClient {
                property: "mars".into(),
                ..input.clone()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(errors(e)[0].pointer, "/property");

    // Production keys follow the flag-write permission; other environments are open to members.
    let me = fx.cx(member(1));
    assert_eq!(
        fx.flags
            .create_sdk_client(
                &me,
                CreateSdkClient {
                    kind: SdkClientKind::Server,
                    ..input.clone()
                }
            )
            .await
            .unwrap_err(),
        AbError::Forbidden
    );
    assert_eq!(
        fx.flags
            .revoke_sdk_client(&me, &server.client_key)
            .await
            .unwrap_err(),
        AbError::Forbidden
    );
    fx.flags
        .create_sdk_client(
            &me,
            CreateSdkClient {
                environment: "staging".into(),
                ..input
            },
        )
        .await
        .unwrap();
}
