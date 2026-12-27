//! Viewer count history on Postgres (plan BD7c1 task A2): five-minute buckets written as
//! `GREATEST` upserts, pruned at 90 days on write, read back aggregated to at most 96 points
//! for people who can read the board, with no person in the payload.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use uuid::Uuid;
use wrapt_boards::ViewerSampler;
use wrapt_boards_api::{
    AddBoardMember, BoardRole, BoardVisibility, BoardsError, CreateBoard, ViewerRange,
};
use wrapt_collab::SessionCounts;

use crate::support::{Fx, user};

const MAYA: u128 = 2;
const BOB: u128 = 3;
const NOOR: u128 = 4;

fn counts(viewers: u32, editors: u32) -> SessionCounts {
    SessionCounts { viewers, editors }
}

async fn samples(fx: &Fx, board: Uuid) -> Vec<(String, i32, i32)> {
    sqlx::query_as(
        "SELECT bucket_start::text, peak_viewers, peak_editors FROM boards.viewer_sample
         WHERE board_id = $1 ORDER BY bucket_start",
    )
    .bind(board)
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

async fn seed(fx: &Fx, board: Uuid, minutes_ago: i64, viewers: i32, editors: i32) {
    sqlx::query(
        "INSERT INTO boards.viewer_sample (board_id, bucket_start, peak_viewers, peak_editors)
         VALUES ($1, to_timestamp(floor((extract(epoch from $2::timestamptz) - $3::bigint * 60) / 300) * 300),
                 $4, $5)
         ON CONFLICT (board_id, bucket_start) DO UPDATE
            SET peak_viewers = GREATEST(boards.viewer_sample.peak_viewers, EXCLUDED.peak_viewers),
                peak_editors = GREATEST(boards.viewer_sample.peak_editors, EXCLUDED.peak_editors)",
    )
    .bind(board)
    .bind(fx.clock.now())
    .bind(minutes_ago)
    .bind(viewers)
    .bind(editors)
    .execute(fx.test.admin())
    .await
    .unwrap();
}

fn sampler(fx: &Fx) -> ViewerSampler {
    ViewerSampler::new(fx.deps.db.clone(), fx.deps.clock.clone())
}

use wrapt_core::time::Clock as _;

#[tokio::test]
async fn a_join_and_a_leave_in_one_bucket_keep_the_peak() {
    let fx = Fx::new().await;
    let board = fx.board(MAYA, "Standup").await.id.as_uuid();
    let s = sampler(&fx);
    s.record(board, counts(1, 1)).await;
    s.record(board, counts(3, 2)).await;
    s.record(board, counts(2, 1)).await;
    let rows = samples(&fx, board).await;
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].1, rows[0].2), (3, 2));
    assert!(rows[0].0.ends_with(":00:00+00") || rows[0].0.contains(":00:00"));
}

#[tokio::test]
async fn a_later_bucket_is_a_new_row_and_empty_rooms_write_nothing() {
    let fx = Fx::new().await;
    let board = fx.board(MAYA, "Standup").await.id.as_uuid();
    let s = sampler(&fx);
    s.record(board, counts(0, 0)).await;
    assert!(samples(&fx, board).await.is_empty());
    s.record(board, counts(1, 1)).await;
    fx.clock.advance(jiff::SignedDuration::from_secs(301));
    s.record(board, counts(2, 0)).await;
    let rows = samples(&fx, board).await;
    assert_eq!(rows.len(), 2);
    assert_eq!((rows[1].1, rows[1].2), (2, 0));
}

#[tokio::test]
async fn boards_are_sampled_separately() {
    let fx = Fx::new().await;
    let a = fx.board(MAYA, "A").await.id.as_uuid();
    let b = fx.board(MAYA, "B").await.id.as_uuid();
    let s = sampler(&fx);
    s.record(a, counts(4, 2)).await;
    s.record(b, counts(1, 1)).await;
    assert_eq!(samples(&fx, a).await[0].1, 4);
    assert_eq!(samples(&fx, b).await[0].1, 1);
}

#[tokio::test]
async fn rows_older_than_ninety_days_are_pruned_on_write() {
    let fx = Fx::new().await;
    let board = fx.board(MAYA, "Old").await.id.as_uuid();
    let other = fx.board(MAYA, "Other").await.id.as_uuid();
    seed(&fx, board, 91 * 24 * 60, 5, 5).await;
    seed(&fx, board, 89 * 24 * 60, 6, 6).await;
    seed(&fx, other, 91 * 24 * 60, 7, 7).await;
    sampler(&fx).record(board, counts(1, 1)).await;
    let peaks: Vec<i32> = samples(&fx, board).await.iter().map(|r| r.1).collect();
    assert_eq!(peaks, vec![6, 1]);
    // Another board's old row waits for its own next write.
    assert_eq!(samples(&fx, other).await.len(), 1);
}

#[tokio::test]
async fn history_aggregates_to_at_most_96_points_oldest_first() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    let board = fx.board(MAYA, "Busy").await;
    let id = board.id.as_uuid();
    // A sample every five minutes for two days, rising with age, plus one outside the window.
    for n in 0..(2 * 24 * 12) {
        seed(&fx, id, n * 5, i32::try_from(n % 7).unwrap() + 1, 1).await;
    }
    for range in [ViewerRange::Day, ViewerRange::Week, ViewerRange::Month] {
        let h = fx
            .service
            .viewer_history(&cx, &board.key, range)
            .await
            .unwrap();
        assert_eq!(h.range, range);
        assert_eq!(h.step_seconds, range.step_seconds());
        assert!(
            !h.items.is_empty() && h.items.len() <= 96,
            "{range:?}: {}",
            h.items.len()
        );
        assert!(h.items.windows(2).all(|w| w[0].at < w[1].at));
    }
    let day = fx
        .service
        .viewer_history(&cx, &board.key, ViewerRange::Day)
        .await
        .unwrap();
    // 24 hours of 15-minute points; every point holds the maximum of its three buckets.
    assert!(day.items.len() >= 95);
    assert!(
        day.items
            .iter()
            .all(|p| p.peak_viewers >= 1 && p.peak_editors == 1)
    );
    let max = day.items.iter().map(|p| p.peak_viewers).max().unwrap();
    assert_eq!(max, 7);
    // Two days of samples are 28 points of 105 minutes in the week range.
    let week = fx
        .service
        .viewer_history(&cx, &board.key, ViewerRange::Week)
        .await
        .unwrap();
    assert!(week.items.len() <= 30);
}

#[tokio::test]
async fn history_leaves_out_what_is_older_than_the_range() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    let board = fx.board(MAYA, "Quiet").await;
    seed(&fx, board.id.as_uuid(), 3 * 24 * 60, 9, 9).await;
    let day = fx
        .service
        .viewer_history(&cx, &board.key, ViewerRange::Day)
        .await
        .unwrap();
    assert!(day.items.is_empty());
    let week = fx
        .service
        .viewer_history(&cx, &board.key, ViewerRange::Week)
        .await
        .unwrap();
    assert_eq!(week.items.len(), 1);
    assert_eq!(week.items[0].peak_viewers, 9);
}

#[tokio::test]
async fn read_access_is_required_and_the_payload_names_nobody() {
    let fx = Fx::new().await;
    let maya = fx.cx_of(MAYA).await;
    let bob = fx.cx_of(BOB).await;
    let noor = fx.cx_of(NOOR).await;
    let board = fx
        .service
        .create(
            &maya,
            CreateBoard {
                title: Some("Private".to_owned()),
                visibility: Some(BoardVisibility::Restricted),
                ..CreateBoard::default()
            },
        )
        .await
        .unwrap();
    fx.service
        .add_member(
            &maya,
            &board.key,
            AddBoardMember {
                principal: user(BOB).as_uuid(),
                role: BoardRole::Viewer,
            },
        )
        .await
        .unwrap();
    sampler(&fx).record(board.id.as_uuid(), counts(2, 1)).await;
    let seen = fx
        .service
        .viewer_history(&bob, &board.key, ViewerRange::Day)
        .await
        .unwrap();
    assert_eq!(seen.items.len(), 1);
    let text = serde_json::to_string(&seen).unwrap();
    for n in [MAYA, BOB, NOOR] {
        assert!(!text.contains(&user(n).as_uuid().to_string()));
    }
    assert!(matches!(
        fx.service
            .viewer_history(&noor, &board.key, ViewerRange::Day)
            .await
            .unwrap_err(),
        BoardsError::NotFound
    ));
    assert!(matches!(
        fx.service
            .viewer_history(&maya, "B-9999", ViewerRange::Day)
            .await
            .unwrap_err(),
        BoardsError::NotFound
    ));
}

#[tokio::test]
async fn a_trashed_board_has_no_history_and_deleting_it_drops_its_samples() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    let board = fx.board(MAYA, "Gone").await;
    let id = board.id.as_uuid();
    sampler(&fx).record(id, counts(1, 1)).await;
    sqlx::query("DELETE FROM boards.board WHERE id = $1")
        .bind(id)
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert!(samples(&fx, id).await.is_empty());
    assert!(matches!(
        fx.service
            .viewer_history(&cx, &board.key, ViewerRange::Day)
            .await
            .unwrap_err(),
        BoardsError::NotFound
    ));
}
