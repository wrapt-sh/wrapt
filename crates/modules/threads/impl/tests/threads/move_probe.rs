//! The move's seat key probe (OV4f plan D5): one stored seat credential is opened with the key the
//! instance runs with.

use std::sync::Arc;

use wrapt_core::KeyProbe;
use wrapt_threads::seats::{AesSeatSecrets, SeatSecrets, probe_pool_credential};
use wrapt_threads_api::BucketSharing;

use crate::support::*;

async fn probe(fx: &Fx, seats: &dyn SeatSecrets) -> KeyProbe {
    probe_pool_credential(fx.test.db(), &fx.cx(admin(1)), seats)
        .await
        .unwrap()
}

#[tokio::test]
async fn the_seat_probe_opens_a_row_the_module_wrote_and_fails_on_another_key() {
    let fx = Fx::with_pool().await;
    assert_eq!(probe(&fx, fx.deps.seats.as_ref()).await, KeyProbe::Empty);
    fx.seat(
        "claude-pool-01",
        BucketSharing::Pooled,
        None,
        2,
        pooling::TOKEN_A,
    )
    .await;
    assert_eq!(probe(&fx, fx.deps.seats.as_ref()).await, KeyProbe::Ok);
    let other: Arc<dyn SeatSecrets> = Arc::new(AesSeatSecrets::new(Some([1u8; 32])));
    match probe(&fx, other.as_ref()).await {
        KeyProbe::Failed(reason) => assert!(reason.contains("threads.pool_credential")),
        other => panic!("{other:?}"),
    }
    let none: Arc<dyn SeatSecrets> = Arc::new(AesSeatSecrets::new(None));
    match probe(&fx, none.as_ref()).await {
        KeyProbe::Failed(reason) => assert!(reason.contains("no seat key"), "{reason}"),
        other => panic!("{other:?}"),
    }
}
