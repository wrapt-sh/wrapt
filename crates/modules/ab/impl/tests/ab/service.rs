//! The keyed read and the kill switch.

use wrapt_ab_api::{AbError, ExperimentStatus, ExperimentUnit, Surface};
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_testkit::ctx_for;

use crate::support::Fx;

fn member_cx(fx: &Fx) -> Ctx {
    ctx_for(
        Principal::new(UserId::new(), Role::Member, PrincipalKind::Session),
        fx.clock.clone(),
    )
}

#[tokio::test]
async fn get_returns_an_experiment_by_key_and_by_id() {
    let fx = Fx::new().await;
    let id = fx.experiment(7).await;
    let cx = member_cx(&fx);
    let by_key = fx.service.get(&cx, "AB-7").await.unwrap();
    assert_eq!(by_key.key, "AB-7");
    assert_eq!(by_key.url, "/ab/AB-7");
    assert_eq!(by_key.title, "Annual plan first");
    assert_eq!(by_key.status, ExperimentStatus::Draft);
    assert_eq!(
        (by_key.surface, by_key.unit_type),
        (Surface::Web, ExperimentUnit::Visitor)
    );
    assert_eq!(by_key.phase, 0);
    let by_id = fx.service.get(&cx, &id.to_string()).await.unwrap();
    assert_eq!(by_id, by_key);
}

#[tokio::test]
async fn get_hides_missing_and_malformed_keys() {
    let fx = Fx::new().await;
    fx.experiment(1).await;
    let cx = member_cx(&fx);
    for key in ["AB-2", "AB-01", "FF-1", "T-1", "nonsense"] {
        assert_eq!(
            fx.service.get(&cx, key).await.unwrap_err(),
            AbError::NotFound,
            "{key}"
        );
    }
}

#[tokio::test]
async fn get_hides_a_restricted_experiment_from_a_member_outside_its_acl() {
    let fx = Fx::new().await;
    let id = fx.experiment(1).await;
    sqlx::query("UPDATE experiments.experiment SET visibility = 'restricted' WHERE id = $1")
        .bind(id)
        .execute(fx.test.admin())
        .await
        .unwrap();
    let cx = member_cx(&fx);
    assert_eq!(
        fx.service.get(&cx, "AB-1").await.unwrap_err(),
        AbError::NotFound
    );
}

#[tokio::test]
async fn the_kill_switch_turns_every_read_off() {
    let fx = Fx::new().await;
    fx.experiment(1).await;
    let cx = member_cx(&fx);
    fx.service.get(&cx, "AB-1").await.unwrap();
    fx.gate(false).await;
    assert_eq!(
        fx.service.get(&cx, "AB-1").await.unwrap_err(),
        AbError::Disabled
    );
    fx.gate(true).await;
    fx.service.get(&cx, "AB-1").await.unwrap();
}
