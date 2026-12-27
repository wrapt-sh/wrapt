//! What agents may do to the CRM directly through the service (CC4 G3, D16): a version is
//! required, no deletes, restores, exports, overrides or stage renames, and a loop run never
//! writes directly (its changes are proposals; the gated REST paths are in `api_crm/review.rs`).

use serde_json::json;
use wrapt_core::actor::AgentKind;
use wrapt_crm_api::{CrmError, ExportEntity};

use crate::support::{Fx, cmd, member};

#[tokio::test]
async fn an_agent_update_without_a_version_is_a_precondition_failure() {
    let fx = Fx::new().await;
    fx.service
        .create_company(&fx.cx(member(1)), cmd(json!({"name": "Kestrel Robotics"})))
        .await
        .unwrap();
    let thread = fx.agent_cx(AgentKind::Thread, true);
    let error = fx
        .service
        .update_company(&thread, "C-1", cmd(json!({"source": "a"})), None)
        .await
        .unwrap_err();
    assert_eq!(error, CrmError::PreconditionRequired);
    let c = fx.service.company(&thread, "C-1").await.unwrap();
    fx.service
        .update_company(&thread, "C-1", cmd(json!({"source": "a"})), Some(c.version))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_loop_run_never_writes_directly_whatever_its_grant() {
    let fx = Fx::new().await;
    let c = fx
        .service
        .create_company(
            &fx.cx(member(1)),
            cmd(json!({"name": "Kestrel Robotics", "deal": {}})),
        )
        .await
        .unwrap();
    let run = fx.agent_cx(AgentKind::LoopRun, true);
    assert_eq!(
        fx.service
            .create_company(&run, cmd(json!({"name": "Tessellate AI"})))
            .await
            .unwrap_err(),
        CrmError::Forbidden
    );
    assert_eq!(
        fx.service
            .update_company(&run, "C-1", cmd(json!({"source": "a"})), Some(c.version))
            .await
            .unwrap_err(),
        CrmError::Forbidden
    );
    assert_eq!(fx.count("company").await, 1);
}

#[tokio::test]
async fn agents_cannot_delete_restore_export_override_or_rename_stages() {
    let fx = Fx::new().await;
    let c = fx
        .service
        .create_company(&fx.cx(member(1)), cmd(json!({"name": "Kestrel Robotics"})))
        .await
        .unwrap();
    for kind in [AgentKind::Thread, AgentKind::LoopRun] {
        let cx = fx.agent_cx(kind, true);
        assert_eq!(
            fx.service
                .delete_company(&cx, "C-1", Some(c.version))
                .await
                .unwrap_err(),
            CrmError::Forbidden
        );
        assert_eq!(
            fx.service
                .export(&cx, ExportEntity::Companies)
                .await
                .unwrap_err(),
            CrmError::Forbidden
        );
        assert_eq!(
            fx.service
                .set_override(
                    &cx,
                    cmd(json!({"subject_kind": "domain", "subject_key": "northwind.example", "target": "C-1"})),
                )
                .await
                .unwrap_err(),
            CrmError::Forbidden
        );
        assert_eq!(
            fx.service
                .rename_stage(&cx, "sales", "demo", cmd(json!({"name": "Shown"})))
                .await
                .unwrap_err(),
            CrmError::Forbidden
        );
    }
    // A company deleted by a person cannot be brought back by an agent.
    fx.service
        .delete_company(&fx.cx(member(1)), "C-1", None)
        .await
        .unwrap();
    assert!(
        fx.service
            .restore_company(&fx.agent_cx(AgentKind::Thread, true), "C-1")
            .await
            .is_err()
    );
}
