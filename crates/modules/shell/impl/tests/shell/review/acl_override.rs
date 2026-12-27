//! R3: creation validators own proposal ACLs on submit and gate.
use crate::support::{review::*, user};
use serde_json::json;
use wrapt_authz::Visibility;
use wrapt_shell_api::{GateOutcome, ProposalAcl, ShellError};

#[tokio::test]
async fn creation_acl_overrides_omitted_or_org_drafts_on_submit_and_gate() {
    for gated in [false, true] {
        for omitted in [false, true] {
            let fx = ReviewFx::new().await;
            *fx.create_handler.controls.authoritative_acl.lock().unwrap() = Some(ProposalAcl {
                visibility: Visibility::Restricted,
                acl_principals: vec![user(1).as_uuid()],
                data_class: None,
            });
            let mut d = draft(
                None,
                "authoritative-acl",
                "name",
                json!("Fictional private creation"),
            );
            d.kind = CREATE.into();
            d.payload = json!({"fields":{"name":"Fictional private creation"}});
            d.acl = (!omitted).then_some(ProposalAcl {
                visibility: Visibility::Org,
                acl_principals: vec![],
                data_class: None,
            });
            let key = if gated {
                match fx.service().gate(&fx.ctx(1), d).await.unwrap() {
                    GateOutcome::Proposed(key) => key,
                    other => panic!("{other:?}"),
                }
            } else {
                fx.service()
                    .submit(&fx.ctx(1), d)
                    .await
                    .unwrap()
                    .proposal
                    .key
            };
            let p = fx.service().get(&fx.ctx(1), &key).await.unwrap();
            let row = fx.stored(p.id).await;
            assert_eq!(row["visibility"], "restricted");
            assert_eq!(row["acl_principals"], json!([user(1)]));
            assert_eq!(
                fx.service().get(&fx.ctx(2), &key).await.unwrap_err(),
                ShellError::NotFound
            );
        }
    }
}
