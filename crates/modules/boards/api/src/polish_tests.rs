//! Shortcut overrides and viewer history against the fake service (BD7c1). The same rules are
//! checked against Postgres in `wrapt-boards`' `shortcuts` and `viewer_history` tests.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};

use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::actor::Actor;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::time::{Clock, ManualClock};

use crate::{
    BoardShortcuts, BoardVisibility, BoardsError, BoardsService, CreateBoard, FakeBoards,
    ViewerRange,
};

fn run<T>(future: impl Future<Output = T>) -> T {
    let mut future = pin!(future);
    let mut cx = Context::from_waker(Waker::noop());
    match future.as_mut().poll(&mut cx) {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("the fake service waited"),
    }
}

fn user(n: u128) -> UserId {
    UserId::from_uuid(Uuid::from_u128(
        0x0192_0000_0000_7000_8000_0000_0000_0000 + n,
    ))
}

fn cx_as(n: u128) -> Ctx {
    let mut principal = Principal::new(user(n), Role::Member, PrincipalKind::Session);
    principal.principal_ids = vec![user(n).as_uuid()];
    let clock: Arc<dyn Clock> = Arc::new(ManualClock::new("2026-11-02T12:00:00Z".parse().unwrap()));
    Ctx::builder(
        Actor::User {
            user_id: principal.user_id,
        },
        principal,
        clock,
    )
    .build()
    .unwrap()
}

fn map(pairs: &[(&str, &str)]) -> BoardShortcuts {
    BoardShortcuts {
        bindings: pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
    }
}

#[test]
fn shortcuts_round_trip_replace_reset_and_stay_per_person() {
    let svc = FakeBoards::default();
    let (maya, bob) = (cx_as(2), cx_as(3));
    assert_eq!(
        run(svc.shortcuts(&maya)).unwrap(),
        BoardShortcuts::default()
    );
    let first = map(&[("select", "w"), ("undo", "mod+u")]);
    assert_eq!(
        run(svc.replace_shortcuts(&maya, first.clone())).unwrap(),
        first
    );
    assert_eq!(run(svc.shortcuts(&maya)).unwrap(), first);
    assert_eq!(run(svc.shortcuts(&bob)).unwrap(), BoardShortcuts::default());
    let second = map(&[("hand", "g")]);
    run(svc.replace_shortcuts(&maya, second.clone())).unwrap();
    assert_eq!(run(svc.shortcuts(&maya)).unwrap(), second);
    run(svc.replace_shortcuts(&maya, BoardShortcuts::default())).unwrap();
    assert_eq!(
        run(svc.shortcuts(&maya)).unwrap(),
        BoardShortcuts::default()
    );
}

#[test]
fn bad_shortcut_maps_are_refused() {
    let svc = FakeBoards::default();
    let maya = cx_as(2);
    let err = run(svc.replace_shortcuts(&maya, map(&[("select", "mod+")]))).unwrap_err();
    assert!(matches!(err, BoardsError::Invalid(_)));
    assert_eq!(
        run(svc.shortcuts(&maya)).unwrap(),
        BoardShortcuts::default()
    );
}

#[test]
fn viewer_history_needs_read_access_and_is_empty_without_sessions() {
    let svc = FakeBoards::default();
    let (maya, bob) = (cx_as(2), cx_as(3));
    let board = run(svc.create(
        &maya,
        CreateBoard {
            title: Some("Private".to_owned()),
            visibility: Some(BoardVisibility::Restricted),
            ..CreateBoard::default()
        },
    ))
    .unwrap();
    let history = run(svc.viewer_history(&maya, &board.key, ViewerRange::Day)).unwrap();
    assert_eq!(history.range, ViewerRange::Day);
    assert!(history.items.is_empty());
    let err = run(svc.viewer_history(&bob, &board.key, ViewerRange::Day)).unwrap_err();
    assert!(matches!(err, BoardsError::NotFound));
}
