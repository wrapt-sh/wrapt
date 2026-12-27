//! Code-defined Tasks views use the same plain query/layout split as shell saved views.
use crate::query_defaults::{and, condition, strings};
use wrapt_core::query::{Filter, Op, QueryRequest, Value};
use wrapt_tasks_api::{BuiltInView, CompletedWindow, TaskViewLayout};

fn open() -> Filter {
    condition(
        "status",
        Op::In,
        strings(&["backlog", "todo", "in_progress", "in_review"]),
    )
}
fn eq(field: &str, value: &str) -> Filter {
    condition(field, Op::Eq, Value::String(value.into()))
}

/// Stable built-in ids, names and portable queries; @me is resolved by the platform runner.
pub(crate) fn built_ins() -> Vec<BuiltInView> {
    let recent = and([
        eq("status", "done"),
        condition(
            "completed_at",
            Op::Gte,
            Value::Relative {
                relative: "-7d".into(),
            },
        ),
    ]);
    // The AST has no IS NOT NULL operator. These complementary strict comparisons select
    // exactly the non-null instants, with no invented lower bound on archive timestamps.
    let archived = Filter::Or {
        or: vec![
            condition(
                "archived_at",
                Op::Lt,
                Value::Relative {
                    relative: "today".into(),
                },
            ),
            condition(
                "archived_at",
                Op::Gte,
                Value::Relative {
                    relative: "today".into(),
                },
            ),
        ],
    };
    [
        (
            "all_open",
            "All open",
            Some(open()),
            CompletedWindow::FourteenDays,
            false,
            "board",
        ),
        (
            "my_assigned",
            "My assigned",
            Some(eq("assignee", "@me")),
            CompletedWindow::FourteenDays,
            false,
            "list",
        ),
        (
            "my_created",
            "My created",
            Some(eq("creator", "@me")),
            CompletedWindow::FourteenDays,
            false,
            "list",
        ),
        (
            "my_subscribed",
            "My subscribed",
            Some(condition("subscribed", Op::Eq, Value::Bool(true))),
            CompletedWindow::FourteenDays,
            false,
            "list",
        ),
        (
            "suggested",
            "Suggested",
            Some(eq("status", "suggested")),
            CompletedWindow::FourteenDays,
            true,
            "list",
        ),
        (
            "overdue",
            "Overdue",
            and([
                open(),
                condition(
                    "due",
                    Op::Lt,
                    Value::Relative {
                        relative: "today".into(),
                    },
                ),
            ]),
            CompletedWindow::FourteenDays,
            false,
            "list",
        ),
        (
            "due_today",
            "Due today",
            and([
                open(),
                condition(
                    "due",
                    Op::Eq,
                    Value::Relative {
                        relative: "today".into(),
                    },
                ),
            ]),
            CompletedWindow::FourteenDays,
            false,
            "list",
        ),
        (
            "due_this_week",
            "Due this week",
            and([
                open(),
                condition(
                    "due",
                    Op::Gte,
                    Value::Relative {
                        relative: "today".into(),
                    },
                ),
                condition(
                    "due",
                    Op::Lte,
                    Value::Relative {
                        relative: "end_of_week".into(),
                    },
                ),
            ]),
            CompletedWindow::FourteenDays,
            false,
            "list",
        ),
        (
            "blocked",
            "Blocked",
            Some(condition("blocked", Op::Eq, Value::Bool(true))),
            CompletedWindow::FourteenDays,
            false,
            "list",
        ),
        (
            "recently_completed",
            "Recently completed",
            recent,
            CompletedWindow::SevenDays,
            false,
            "list",
        ),
        (
            "canceled",
            "Canceled",
            Some(eq("status", "canceled")),
            CompletedWindow::FourteenDays,
            false,
            "list",
        ),
        (
            "archived",
            "Archived",
            Some(archived),
            CompletedWindow::All,
            true,
            "list",
        ),
    ]
    .into_iter()
    .map(
        |(id, name, filter, completed_window, include_suggested, view)| BuiltInView {
            id: id.into(),
            name: name.into(),
            query: QueryRequest {
                filter,
                ..QueryRequest::default()
            },
            layout: TaskViewLayout {
                view: view.into(),
                completed_window,
                include_suggested,
                base_view: None,
                properties: vec![
                    "priority".into(),
                    "assignee_id".into(),
                    "labels".into(),
                    "due_date".into(),
                ],
            },
        },
    )
    .collect()
}
