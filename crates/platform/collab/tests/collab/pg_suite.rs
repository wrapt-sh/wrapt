//! The whole contract suite over `PgCollabStore`, the canonical DDL and a fake authority: one
//! test per scenario, with a compaction watermark that follows a projection; the compaction
//! scenarios again with the default watermark (the latest `seq`).

use crate::support;

mod projected {
    wrapt_collab::contract_tests!(super::support::projected);
}

mod socket {
    wrapt_collab::contract_socket_tests!(super::support::projected);
}

mod latest_watermark {
    use wrapt_collab::contract::compaction;

    use super::support::latest;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rows_fold_up_to_the_latest_seq_without_a_projection() {
        let h = latest().await;
        compaction::old_projected_rows_fold_into_a_snapshot_and_the_document_is_unchanged(&h).await;
        let h = latest().await;
        compaction::only_rows_older_than_60_seconds_and_not_newer_than_the_projection_fold(&h)
            .await;
        let h = latest().await;
        compaction::a_repeated_compaction_never_lowers_the_snapshot(&h).await;
    }
}
