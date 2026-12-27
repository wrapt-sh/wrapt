//! The meetings list and the action-items list cost the same statements and transactions for a
//! few rows and for many rows with distinct people (performance plan PF-12, PF-13), and a date
//! filter does not read the time-zone catalogs per statement.

use uuid::Uuid;
use wrapt_core::Date;
use wrapt_core::principal::Role;
use wrapt_identity::SeedUser;
use wrapt_meetings_api::dto::{ActionItemsQuery, ListMeetings};
use wrapt_testkit::statements;

use super::support::{Fx, user};

const FIRST_EXTRA: u128 = 100;

async fn extra_users(f: &Fx, count: u128) {
    let emails: Vec<String> = (0..count)
        .map(|i| format!("p{}@wrapt.example", FIRST_EXTRA + i))
        .collect();
    let handles: Vec<String> = (0..count)
        .map(|i| format!("@p{}", FIRST_EXTRA + i))
        .collect();
    let names: Vec<String> = (0..count)
        .map(|i| format!("Person {} Example", FIRST_EXTRA + i))
        .collect();
    let seeds: Vec<SeedUser> = (0..count)
        .map(|i| SeedUser {
            id: user(FIRST_EXTRA + i),
            email: &emails[i as usize],
            handle: &handles[i as usize],
            display_name: &names[i as usize],
            role: Role::Member,
        })
        .collect();
    f.identity.seed_users(&seeds).await.unwrap();
}

fn settled(statements: Vec<String>) -> Vec<String> {
    statements
        .into_iter()
        .filter(|s| !s.starts_with("SET SESSION AUTHORIZATION"))
        .collect()
}

/// `count` meetings, each with two internal participants no other meeting has.
async fn meetings(f: &Fx, count: u128) {
    extra_users(f, count * 2).await;
    for i in 0..count {
        let id = f
            .calendar_meeting(
                &format!("Sync {i}"),
                &format!("2026-09-{:02}T10:00:00Z", 1 + i % 28),
            )
            .await;
        for k in 0..2 {
            let n = FIRST_EXTRA + i * 2 + k;
            f.add_participant(
                id,
                &format!("Person {n}"),
                &format!("p{n}@wrapt.example"),
                Some(n),
                true,
            )
            .await;
        }
    }
}

#[tokio::test]
async fn list_costs_the_same_statements_for_five_and_fifty_meetings() {
    let f = Fx::new().await;
    meetings(&f, 50).await;
    let cx = f.session(1, Role::Member);
    let run = |limit: u16| {
        let (f, cx) = (&f, &cx);
        async move {
            let capture = statements::capture();
            let page = f
                .svc
                .list(
                    cx,
                    ListMeetings {
                        limit: Some(limit),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            let log = settled(capture.finish());
            assert_eq!(page.items.len(), usize::from(limit));
            for item in &page.items {
                assert_eq!(item.participants.people.len(), 2);
                assert!(item.participants.people[0].name.ends_with("Example"));
            }
            (log.len(), statements::begin_count(&log))
        }
    };
    run(5).await; // warm the pool
    let (few, few_tx) = run(5).await;
    let (many, many_tx) = run(50).await;
    assert_eq!(few, many, "statements");
    assert_eq!(few_tx, many_tx, "transactions");
}

#[tokio::test]
async fn action_items_cost_the_same_statements_for_five_and_a_hundred_rows() {
    let f = Fx::new().await;
    extra_users(&f, 100).await;
    let meeting = f.calendar_meeting("Planning", "2026-09-20T10:00:00Z").await;
    for i in 0..100u128 {
        sqlx::query(
            "INSERT INTO meetings.action_item (id, meeting_id, text, suggested_owner_user_id, \
               owner_side) VALUES ($1, $2, $3, $4, 'internal')",
        )
        .bind(Uuid::now_v7())
        .bind(meeting)
        .bind(format!("Item {i}"))
        .bind(user(FIRST_EXTRA + i).as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
    }
    let cx = f.session(1, Role::Member);
    let run = |limit: u16| {
        let (f, cx) = (&f, &cx);
        async move {
            let capture = statements::capture();
            let page = f
                .svc
                .action_items(
                    cx,
                    ActionItemsQuery {
                        limit: Some(limit),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            let log = settled(capture.finish());
            assert_eq!(page.items.len(), usize::from(limit));
            assert!(page.items.iter().all(|r| {
                r.item
                    .owner
                    .as_ref()
                    .is_some_and(|o| o.name.ends_with("Example"))
            }));
            (log.len(), statements::begin_count(&log))
        }
    };
    run(5).await;
    let (few, few_tx) = run(5).await;
    let (many, many_tx) = run(100).await;
    assert_eq!(few, many, "statements");
    assert_eq!(few_tx, many_tx, "transactions");
}

#[tokio::test]
async fn a_date_filter_does_not_read_the_time_zone_catalogs() {
    let f = Fx::new().await;
    let a = f.calendar_meeting("Standup", "2026-09-20T23:30:00Z").await;
    let b = f.calendar_meeting("Review", "2026-09-21T10:00:00Z").await;
    sqlx::query("UPDATE meetings.meeting SET timezone = 'Not/AZone' WHERE id = $1")
        .bind(a)
        .execute(f.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE meetings.meeting SET timezone = 'asia/tokyo' WHERE id = $1")
        .bind(b)
        .execute(f.test.admin())
        .await
        .unwrap();
    let cx = f.session(1, Role::Member);
    let day: Date = "2026-09-21".parse().unwrap();
    let q = ListMeetings {
        from: Some(day),
        to: Some(day),
        ..Default::default()
    };
    // The first filtered list reads the zone names once for the process; later ones never do.
    f.svc.list(&cx, q.clone()).await.unwrap();
    let capture = statements::capture();
    let page = f.svc.list(&cx, q).await.unwrap();
    let log = capture.finish();
    // The unknown zone falls back to UTC (20 Oct 23:30), Tokyo puts 10:00Z on the 21st.
    let keys: Vec<_> = page.items.iter().map(|m| m.title.as_str()).collect();
    assert_eq!(keys, ["Review"]);
    assert!(
        log.iter()
            .all(|s| !s.contains("pg_timezone_names") && !s.contains("pg_timezone_abbrevs")),
        "{log:#?}"
    );
}
