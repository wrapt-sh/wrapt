//! Direct conformance tests for the reusable D3 module handler.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;
use serde_json::json;
use support::{ctx_of, principal, review::*, with_classes};
use wrapt_core::principal::DataClass;
use wrapt_core::{ErrorCode, Version};
use wrapt_shell_api::*;

#[tokio::test]
async fn fixture_ledger_fences_absent_attempts_and_returns_recorded_result_before_authz() {
    let fx = ReviewFx::new().await;
    let t = fx.target(json!({"name":"A"})).await;
    let p = fx
        .service()
        .submit(&fx.ctx(1), draft(Some(&t), "ledger", "name", json!("B")))
        .await
        .unwrap()
        .proposal;
    let v = fx.view(&p).await;
    assert_eq!(
        fx.handler
            .settle(p.id, Operation::Apply, Attempt(1))
            .await
            .unwrap(),
        Settled::NotApplied
    );
    assert_eq!(
        fx.handler
            .apply(
                &fx.ctx(1),
                &ApplyCall {
                    view: &v,
                    edits: None,
                    attempt: Attempt(1)
                }
            )
            .await
            .unwrap_err(),
        ApplyError::Fenced
    );
    let applied = fx
        .handler
        .apply(
            &fx.ctx(1),
            &ApplyCall {
                view: &v,
                edits: None,
                attempt: Attempt(2),
            },
        )
        .await
        .unwrap();
    assert_eq!(applied.inverse, json!({"name":"A"}));
    assert_eq!(applied.version, Some(Version::try_from(2).unwrap()));
    fx.restrict_target(&t, &[2]).await;
    assert!(matches!(
        fx.handler.render_diff(&fx.ctx(1), &v).await,
        Err(ApplyError::Refused {
            code: ErrorCode::NotFound,
            ..
        })
    ));
    assert_eq!(
        fx.handler
            .apply(
                &fx.ctx(1),
                &ApplyCall {
                    view: &v,
                    edits: None,
                    attempt: Attempt(1)
                }
            )
            .await
            .unwrap(),
        applied
    );
    assert_eq!(
        fx.handler
            .settle(p.id, Operation::Apply, Attempt(9))
            .await
            .unwrap(),
        Settled::Applied(applied)
    );
    assert_eq!(fx.effects(p.id).await, 1);
}

#[tokio::test]
async fn fixture_field_permissions_stale_revert_and_effective_diff() {
    let fx = ReviewFx::new().await;
    let t = fx.target(json!({"email":"a@acme.example"})).await;
    let privileged = ctx_of(with_classes(principal(1), &[DataClass::CrmPii]), &fx.clock);
    let p = fx
        .service()
        .submit(
            &privileged,
            draft(Some(&t), "email", "email", json!("b@acme.example")),
        )
        .await
        .unwrap()
        .proposal;
    let mut v = fx.view(&p).await;
    v.edits = Some(json!({"email":"c@acme.example"}));
    assert!(matches!(
        fx.handler
            .apply(
                &fx.ctx(1),
                &ApplyCall {
                    view: &v,
                    edits: None,
                    attempt: Attempt(1)
                }
            )
            .await,
        Err(ApplyError::Refused {
            code: ErrorCode::Forbidden,
            ..
        })
    ));
    let result = fx
        .handler
        .apply(
            &privileged,
            &ApplyCall {
                view: &v,
                edits: None,
                attempt: Attempt(2),
            },
        )
        .await
        .unwrap();
    v.applied = Some(result.clone());
    let diff =
        serde_json::to_value(fx.handler.render_diff(&privileged, &v).await.unwrap()).unwrap();
    assert_eq!(diff["rows"][0]["before"], "a@acme.example");
    assert_eq!(diff["rows"][0]["after"], "c@acme.example");
    assert_eq!(diff["rows"][0]["proposed"], "b@acme.example");
    assert_eq!(diff["rows"][0]["edited"], true);
    assert_eq!(
        fx.handler.render_diff(&fx.ctx(2), &v).await.unwrap(),
        DiffDoc::EntityPatch { rows: vec![] }
    );
    assert!(matches!(
        fx.handler
            .revert(
                &fx.ctx(1),
                &RevertCall {
                    view: &v,
                    applied: &result,
                    attempt: Attempt(3)
                }
            )
            .await,
        Err(ApplyError::Refused {
            code: ErrorCode::Forbidden,
            ..
        })
    ));
    let reverted = fx
        .handler
        .revert(
            &privileged,
            &RevertCall {
                view: &v,
                applied: &result,
                attempt: Attempt(4),
            },
        )
        .await
        .unwrap();
    assert_eq!(reverted.version, Some(Version::try_from(3).unwrap()));
    assert_eq!(
        fx.handler
            .settle(p.id, Operation::Revert, Attempt(4))
            .await
            .unwrap(),
        Settled::Reverted(reverted)
    );
    assert!(matches!(
        fx.handler.validate(&privileged, &v, None).await,
        Err(ApplyError::Stale { .. })
    ));
}

#[tokio::test]
async fn fixture_text_creation_and_outbound_obey_class_contracts() {
    let fx = ReviewFx::new().await;
    let t = fx.target(json!({"body":"A","text":"A"})).await;
    for (kind, payload) in [
        (
            TEXT,
            json!({"field":"body","before_md":"claimed","after_md":"B"}),
        ),
        (CREATE, json!({"fields":{"name":"New fixture"}})),
        (POST, json!({"channel":"web","text":"B"})),
    ] {
        let mut d = draft(
            if kind == CREATE { None } else { Some(&t) },
            kind,
            "body",
            json!("B"),
        );
        d.kind = kind.into();
        d.payload = payload;
        let p = fx.service().submit(&fx.ctx(1), d).await.unwrap().proposal;
        let mut v = fx.view(&p).await;
        let h = fx.deps.registry.apply_handler(kind).unwrap();
        if kind == TEXT {
            v.edits = Some(json!({"body":"C"}));
            let diff = serde_json::to_value(h.render_diff(&fx.ctx(1), &v).await.unwrap()).unwrap();
            assert_eq!(diff["before_md"], "A");
            assert_eq!(diff["after_md"], "C");
            assert_eq!(diff["proposed_md"], "B");
        }
        let result = h
            .apply(
                &fx.ctx(1),
                &ApplyCall {
                    view: &v,
                    edits: None,
                    attempt: Attempt(1),
                },
            )
            .await
            .unwrap();
        if kind == CREATE {
            assert!(result.created_ref.is_some());
            v.target = Some(Target {
                reference: result.created_ref.clone().unwrap(),
                id: result.created_id.unwrap(),
            });
            assert!(matches!(
                h.revert(
                    &fx.token_ctx(1, &["crm:read"]),
                    &RevertCall {
                        view: &v,
                        applied: &result,
                        attempt: Attempt(2)
                    }
                )
                .await,
                Err(ApplyError::Refused {
                    code: ErrorCode::Forbidden,
                    ..
                })
            ));
        }
        if kind == POST {
            assert_eq!(
                h.revert(
                    &fx.ctx(1),
                    &RevertCall {
                        view: &v,
                        applied: &result,
                        attempt: Attempt(2)
                    }
                )
                .await
                .unwrap_err(),
                ApplyError::Unsupported
            );
        }
    }
}

#[tokio::test]
async fn fixture_empty_creation_revert_still_requires_module_write() {
    let fx = ReviewFx::new().await;
    let mut d = draft(None, "empty-create", "name", json!(null));
    d.kind = CREATE.into();
    d.payload = json!({"fields":{}});
    let p = fx.service().submit(&fx.ctx(1), d).await.unwrap().proposal;
    let mut v = fx.view(&p).await;
    let h = fx.deps.registry.apply_handler(CREATE).unwrap();
    let applied = h
        .apply(
            &fx.ctx(1),
            &ApplyCall {
                view: &v,
                edits: None,
                attempt: Attempt(1),
            },
        )
        .await
        .unwrap();
    v.target = Some(Target {
        id: applied.created_id.unwrap(),
        reference: applied.created_ref.clone().unwrap(),
    });
    assert!(matches!(
        h.revert(
            &fx.token_ctx(1, &["crm:read"]),
            &RevertCall {
                view: &v,
                applied: &applied,
                attempt: Attempt(2)
            }
        )
        .await,
        Err(ApplyError::Refused {
            code: ErrorCode::Forbidden,
            ..
        })
    ));
}

#[tokio::test]
async fn fixture_text_diff_redacts_classified_fields() {
    let fx = ReviewFx::new().await;
    let t = fx.target(json!({"email":"old@acme.example"})).await;
    let cx = ctx_of(with_classes(principal(1), &[DataClass::CrmPii]), &fx.clock);
    let mut d = draft(Some(&t), "text-pii", "email", json!("new@acme.example"));
    d.kind = TEXT.into();
    d.payload = json!({"field":"email","before_md":"claimed","after_md":"new@acme.example"});
    let p = fx.service().submit(&cx, d).await.unwrap().proposal;
    let hidden = serde_json::to_value(fx.service().get(&fx.ctx(2), &p.key).await.unwrap()).unwrap();
    assert_eq!(hidden["redacted"], true);
    assert!(!hidden.to_string().contains("old@acme.example"));
    assert!(!hidden.to_string().contains("new@acme.example"));
}
