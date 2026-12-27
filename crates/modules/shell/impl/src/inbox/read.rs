//! Reading the Inbox (plan D6 to D8): the tabs, counts and the visible-item predicate that every
//! read and action shares.
//!
//! The read rule: the caller sees only its own items, and of those only the ones whose subject it
//! can read *now* (`wrapt_graph::sql::push_readable`, evaluated in the same statement as the
//! read or the lock), and, for a scoped token, only with `inbox:read`. An overflow item shows
//! only while the caller can read at least one occurrence folded into it, and every folded count
//! counts only occurrences whose own subject the caller can read.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::Value;
use sqlx::{Postgres, QueryBuilder};
use uuid::Uuid;
use wrapt_authz::module_readable;
use wrapt_core::ErrorCode;
use wrapt_core::HasErrorCode;
use wrapt_core::principal::{Principal, ProjectSet};
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_graph::sql::{push_readable, push_readable_join, push_readable_on};
use wrapt_shell_api::ShellError;

use super::model::{ListRow, VIEW_COLUMNS, internal};

/// The tabs of the Inbox (ADR-0090 "API").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tab {
    All,
    NeedsAction,
    Mentions,
    Review,
    Done,
    Snoozed,
}

impl Tab {
    pub(crate) const ALL: [Self; 6] = [
        Self::All,
        Self::NeedsAction,
        Self::Mentions,
        Self::Review,
        Self::Done,
        Self::Snoozed,
    ];

    pub(crate) fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.as_str() == s)
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::NeedsAction => "needs_action",
            Self::Mentions => "mentions",
            Self::Review => "review",
            Self::Done => "done",
            Self::Snoozed => "snoozed",
        }
    }

    /// The tab's rows, as a `WHERE` term over the alias `i`.
    const fn filter(self) -> &'static str {
        match self {
            Self::All => "i.state = 'open'",
            Self::NeedsAction => {
                "i.state = 'open' AND i.class IN ('review_request', 'action_item', \
                 'decision_due', 'alert')"
            }
            Self::Mentions => "i.state = 'open' AND i.class IN ('assignment', 'mention')",
            Self::Review => "i.state = 'open' AND i.class = 'review_request'",
            Self::Done => "i.state IN ('done', 'resolved')",
            Self::Snoozed => "i.state = 'snoozed'",
        }
    }

    /// Whether open items sharing a group key collapse into one row.
    const fn collapses(self) -> bool {
        !matches!(self, Self::Done | Self::Snoozed)
    }
}

/// Why a list could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum ReadError {
    /// A shell error.
    #[error(transparent)]
    Shell(#[from] ShellError),
    /// The cursor is not one this endpoint issued.
    #[error("the cursor is not valid")]
    BadCursor,
    /// The cursor was issued for another tab.
    #[error("the cursor belongs to another tab")]
    CursorMismatch,
}

impl HasErrorCode for ReadError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::Shell(e) => e.error_code(),
            Self::BadCursor => ErrorCode::InvalidQuery,
            Self::CursorMismatch => ErrorCode::CursorMismatch,
        }
    }
}

/// How a sort key compares and travels in a cursor.
#[derive(Debug, Clone, Copy)]
enum Kind {
    Int,
    Time,
    Id,
}

#[derive(Debug, Clone, Copy)]
struct Key {
    expr: &'static str,
    asc: bool,
    kind: Kind,
}

const SEVERITY_RANK: &str = "(CASE v.severity WHEN 'bad' THEN 0 WHEN 'warn' THEN 1 ELSE 2 END)";
const NO_DUE: &str = "(v.due_at IS NULL)::int";
const DUE: &str = "COALESCE(v.due_at, 'epoch'::timestamptz)";

/// Needs action: severity, then due date (none last), then newest. Others: newest first
/// (done: last change; snoozed: soonest return).
fn keys(tab: Tab) -> &'static [Key] {
    const NEEDS_ACTION: [Key; 5] = [
        Key {
            expr: SEVERITY_RANK,
            asc: true,
            kind: Kind::Int,
        },
        Key {
            expr: NO_DUE,
            asc: true,
            kind: Kind::Int,
        },
        Key {
            expr: DUE,
            asc: true,
            kind: Kind::Time,
        },
        Key {
            expr: "v.created_at",
            asc: false,
            kind: Kind::Time,
        },
        Key {
            expr: "v.id",
            asc: false,
            kind: Kind::Id,
        },
    ];
    const NEWEST: [Key; 2] = [
        Key {
            expr: "v.created_at",
            asc: false,
            kind: Kind::Time,
        },
        Key {
            expr: "v.id",
            asc: false,
            kind: Kind::Id,
        },
    ];
    const DONE: [Key; 2] = [
        Key {
            expr: "v.updated_at",
            asc: false,
            kind: Kind::Time,
        },
        Key {
            expr: "v.id",
            asc: false,
            kind: Kind::Id,
        },
    ];
    const SNOOZED: [Key; 2] = [
        Key {
            expr: "COALESCE(v.snoozed_until, 'epoch'::timestamptz)",
            asc: true,
            kind: Kind::Time,
        },
        Key {
            expr: "v.id",
            asc: true,
            kind: Kind::Id,
        },
    ];
    match tab {
        Tab::NeedsAction => &NEEDS_ACTION,
        Tab::All | Tab::Mentions | Tab::Review => &NEWEST,
        Tab::Done => &DONE,
        Tab::Snoozed => &SNOOZED,
    }
}

/// The values of a row's sort keys, in the order of [`keys`].
fn key_values(tab: Tab, row: &ListRow) -> Vec<Value> {
    let item = &row.item;
    let time = |t: Timestamp| Value::String(t.to_string());
    let id = || Value::String(item.id.to_string());
    let epoch = || Value::String("1970-01-01T00:00:00Z".to_owned());
    match tab {
        Tab::NeedsAction => {
            let rank = match item.severity.as_str() {
                "bad" => 0,
                "warn" => 1,
                _ => 2,
            };
            vec![
                Value::from(rank),
                Value::from(i32::from(item.due_at.is_none())),
                item.due_at.map_or_else(epoch, time),
                time(item.created_at),
                id(),
            ]
        }
        Tab::All | Tab::Mentions | Tab::Review => vec![time(item.created_at), id()],
        Tab::Done => vec![time(item.updated_at), id()],
        Tab::Snoozed => vec![item.snoozed_until.map_or_else(epoch, time), id()],
    }
}

fn encode_cursor(tab: Tab, values: &[Value]) -> String {
    let body = serde_json::json!({ "t": tab.as_str(), "k": values });
    URL_SAFE_NO_PAD.encode(body.to_string())
}

fn decode_cursor(tab: Tab, text: &str) -> Result<Vec<Value>, ReadError> {
    let bytes = URL_SAFE_NO_PAD
        .decode(text)
        .map_err(|_| ReadError::BadCursor)?;
    let body: Value = serde_json::from_slice(&bytes).map_err(|_| ReadError::BadCursor)?;
    let issued_for = body
        .get("t")
        .and_then(Value::as_str)
        .ok_or(ReadError::BadCursor)?;
    if Tab::parse(issued_for).is_none() {
        return Err(ReadError::BadCursor);
    }
    if issued_for != tab.as_str() {
        return Err(ReadError::CursorMismatch);
    }
    let values = body
        .get("k")
        .and_then(Value::as_array)
        .ok_or(ReadError::BadCursor)?;
    if values.len() != keys(tab).len() {
        return Err(ReadError::BadCursor);
    }
    Ok(values.clone())
}

/// The project term of the read rule (ADR-0112): an item of project P is visible only when the
/// principal's project set contains P; an item without a project is personal and stays visible.
/// Nothing is pushed for `Unscoped` (isolation off) or `All`, so the legacy statement is unchanged.
fn push_project_term(qb: &mut QueryBuilder<Postgres>, principal: &Principal) {
    if let ProjectSet::List(ids) = &principal.projects {
        qb.push(" AND (i.project_id IS NULL OR i.project_id = ANY(");
        qb.push_bind(ids.clone());
        qb.push("))");
    }
}

/// Pushes the read rule over the alias `i`: the caller's own items, in a project the caller
/// reaches (or none), with a readable subject, an overflow item only with a readable occurrence.
pub(crate) fn push_visible(
    qb: &mut QueryBuilder<Postgres>,
    principal: &Principal,
) -> Result<(), ShellError> {
    qb.push("i.recipient_id = ");
    qb.push_bind(principal.user_id.as_uuid());
    push_project_term(qb, principal);
    qb.push(" AND (i.subject_id IS NULL OR ");
    push_readable(qb, principal, "i.subject_id").map_err(internal)?;
    qb.push(
        ") AND (NOT i.overflow OR EXISTS (SELECT 1 FROM shell.inbox_occurrence ov \
             WHERE ov.item_id = i.id AND ov.folded AND (ov.subject_id IS NULL OR ",
    );
    push_readable(qb, principal, "ov.subject_id").map_err(internal)?;
    qb.push(")))");
    Ok(())
}

/// The read rule of [`push_visible`] in JOIN form, over the aliases `i` (the item), `e` (its
/// subject) and `vo` (the caller's overflow items with a readable folded occurrence), all joined
/// by [`push_scan`]; the same rule, but the planner can run the subject check as one hash join
/// instead of a hashed subplan over all of `graph.entity`, and the overflow check is one set
/// built once instead of a probe per open item (PF-01).
fn push_visible_join(
    qb: &mut QueryBuilder<Postgres>,
    principal: &Principal,
) -> Result<(), ShellError> {
    qb.push("i.recipient_id = ");
    qb.push_bind(principal.user_id.as_uuid());
    push_project_term(qb, principal);
    qb.push(" AND (i.subject_id IS NULL OR ");
    push_readable_on(qb, principal, "e").map_err(internal)?;
    qb.push(") AND (NOT i.overflow OR vo.item_id IS NOT NULL)");
    Ok(())
}

/// The overflow items of the caller that have a folded occurrence whose subject they can read,
/// one row each (`item_id`), as a derived table to LEFT JOIN as `vo`.
fn push_overflow_visible(
    qb: &mut QueryBuilder<Postgres>,
    principal: &Principal,
) -> Result<(), ShellError> {
    qb.push(
        " LEFT JOIN (SELECT ov.item_id FROM shell.inbox_item oi \
         JOIN shell.inbox_occurrence ov ON ov.item_id = oi.id AND ov.folded",
    );
    push_readable_join(qb, "ov.subject_id", "oe").map_err(internal)?;
    qb.push(" WHERE oi.overflow AND oi.recipient_id = ");
    qb.push_bind(principal.user_id.as_uuid());
    qb.push(" AND (ov.subject_id IS NULL OR ");
    push_readable_on(qb, principal, "oe").map_err(internal)?;
    qb.push(") GROUP BY ov.item_id) vo ON vo.item_id = i.id");
    Ok(())
}

/// `SELECT <columns> FROM shell.inbox_item i LEFT JOIN graph.entity e ... WHERE <read rule> AND
/// <condition>`: the caller's visible items matching `condition`.
fn push_scan(
    qb: &mut QueryBuilder<Postgres>,
    principal: &Principal,
    columns: &str,
    condition: impl FnOnce(&mut QueryBuilder<Postgres>),
) -> Result<(), ShellError> {
    qb.push(format!("SELECT {columns} FROM shell.inbox_item i"));
    push_readable_join(qb, "i.subject_id", "e").map_err(internal)?;
    push_overflow_visible(qb, principal)?;
    qb.push(" WHERE ");
    push_visible_join(qb, principal)?;
    qb.push(" AND ");
    condition(qb);
    Ok(())
}

/// What to select.
enum Scope<'a> {
    Tab(Tab),
    Ids(&'a [Uuid]),
}

/// Starts the statement with the narrow set `v`: the visible rows of `scope` with only the
/// columns a sort key, a cursor or a filter reads, a group's rows numbered (`rn`, the newest
/// first) and counted (`group_count`) when `collapse` is set. The wide columns are read for the
/// page only (see [`push_wide`]).
fn push_view(
    qb: &mut QueryBuilder<Postgres>,
    principal: &Principal,
    scope: &Scope<'_>,
    collapse: bool,
) -> Result<(), ShellError> {
    let partition = if collapse {
        "COALESCE(i.group_key, i.id::text)"
    } else {
        "i.id::text"
    };
    qb.push("WITH v AS (");
    push_scan(
        qb,
        principal,
        &format!(
            "i.id, i.recipient_id, i.type_id, i.group_key, i.severity, i.due_at, i.created_at, \
             i.updated_at, i.snoozed_until, i.seen_at, \
             row_number() OVER (PARTITION BY {partition} ORDER BY i.created_at DESC, i.id DESC) AS rn, \
             count(*) OVER (PARTITION BY {partition}) AS group_count"
        ),
        |qb| match scope {
            Scope::Tab(tab) => {
                qb.push(tab.filter());
            }
            Scope::Ids(ids) => {
                qb.push("i.id = ANY(");
                qb.push_bind(ids.to_vec());
                qb.push(")");
            }
        },
    )?;
    qb.push(")");
    Ok(())
}

/// Ends a statement started by [`push_view`] and a `page` CTE (`id`, `group_count`): the wide
/// columns of the page's rows only (`pw`, shown under the alias `v`), each with its folded count,
/// in `order` (a list of the sort keys).
///
/// The folded count of a row is the number of occurrences folded into it (and, when it collapses
/// a group, into the open items of its group) whose own subject the caller can read. It is
/// computed for the whole page at once: the members of every page row (itself and, for a group,
/// the group's open items), then one join with the folded occurrences, grouped by page row.
fn push_wide(
    qb: &mut QueryBuilder<Postgres>,
    principal: &Principal,
    collapse: bool,
    order: &str,
) -> Result<(), ShellError> {
    qb.push(format!(
        ", pw AS (SELECT {VIEW_COLUMNS}, v.project_id, page.group_count FROM page \
         JOIN shell.inbox_item v ON v.id = page.id), \
         members AS (SELECT pw.id AS pid, pw.id AS mid FROM pw"
    ));
    if collapse {
        qb.push(
            " UNION SELECT pw.id, m.id FROM pw JOIN shell.inbox_item m \
             ON m.recipient_id = pw.recipient_id AND m.group_key = pw.group_key \
             AND m.state = 'open' WHERE pw.group_key IS NOT NULL",
        );
    }
    qb.push(
        "), fc AS (SELECT mm.pid, count(*) AS n FROM members mm \
         JOIN shell.inbox_occurrence o ON o.item_id = mm.mid AND o.folded",
    );
    push_readable_join(qb, "o.subject_id", "oe").map_err(internal)?;
    qb.push(" WHERE (o.subject_id IS NULL OR ");
    push_readable_on(qb, principal, "oe").map_err(internal)?;
    qb.push(format!(
        ") GROUP BY mm.pid) SELECT {VIEW_COLUMNS}, v.project_id, v.group_count, COALESCE(fc.n, 0) AS folded_count \
         FROM pw v LEFT JOIN fc ON fc.pid = v.id ORDER BY {order}"
    ));
    Ok(())
}

fn order_by(sort: &[Key]) -> String {
    sort.iter()
        .map(|k| format!("{} {}", k.expr, if k.asc { "ASC" } else { "DESC" }))
        .collect::<Vec<_>>()
        .join(", ")
}

/// A page of the caller's items.
pub(crate) struct Page {
    pub rows: Vec<ListRow>,
    pub next_cursor: Option<String>,
}

/// The inbox scope of a token or agent: `inbox:read` (or higher).
pub(crate) fn require_read(principal: &Principal) -> Result<(), ShellError> {
    if module_readable(principal, "inbox") {
        Ok(())
    } else {
        Err(ShellError::Forbidden)
    }
}

/// One page of `tab`.
pub(crate) async fn list(
    tx: &mut Tx,
    principal: &Principal,
    tab: Tab,
    cursor: Option<&str>,
    limit: u16,
) -> Result<Page, ReadError> {
    require_read(principal)?;
    let sort = keys(tab);
    let after = cursor.map(|c| decode_cursor(tab, c)).transpose()?;
    let collapse = tab.collapses();
    let mut qb = QueryBuilder::<Postgres>::new("");
    push_view(&mut qb, principal, &Scope::Tab(tab), collapse)?;
    qb.push(", page AS (SELECT v.id, v.group_count FROM v WHERE v.rn = 1");
    if let Some(values) = &after {
        qb.push(" AND (");
        for (i, key) in sort.iter().enumerate() {
            if i > 0 {
                qb.push(" OR ");
            }
            qb.push("(");
            for (j, earlier) in sort.iter().enumerate().take(i) {
                qb.push(format!("{} = ", earlier.expr));
                push_value(&mut qb, earlier.kind, &values[j])?;
                qb.push(" AND ");
            }
            qb.push(format!("{} {} ", key.expr, if key.asc { ">" } else { "<" }));
            push_value(&mut qb, key.kind, &values[i])?;
            qb.push(")");
        }
        qb.push(")");
    }
    qb.push(format!(" ORDER BY {} LIMIT ", order_by(sort)));
    qb.push_bind(i64::from(limit) + 1);
    qb.push(") ");
    push_wide(&mut qb, principal, collapse, &order_by(sort))?;
    let mut rows: Vec<ListRow> = qb
        .build_query_as::<ListRow>()
        .fetch_all(&mut **tx)
        .await
        .map_err(internal)?;
    let more = rows.len() > usize::from(limit);
    rows.truncate(usize::from(limit));
    let next_cursor = if more {
        rows.last().map(|r| encode_cursor(tab, &key_values(tab, r)))
    } else {
        None
    };
    Ok(Page { rows, next_cursor })
}

fn push_value(qb: &mut QueryBuilder<Postgres>, kind: Kind, value: &Value) -> Result<(), ReadError> {
    match kind {
        Kind::Int => {
            let n = value
                .as_i64()
                .and_then(|n| i32::try_from(n).ok())
                .ok_or(ReadError::BadCursor)?;
            qb.push_bind(n);
        }
        Kind::Time => {
            let t: Timestamp = value
                .as_str()
                .and_then(|s| s.parse().ok())
                .ok_or(ReadError::BadCursor)?;
            qb.push_bind(t);
        }
        Kind::Id => {
            let id: Uuid = value
                .as_str()
                .and_then(|s| s.parse().ok())
                .ok_or(ReadError::BadCursor)?;
            qb.push_bind(id);
        }
    }
    Ok(())
}

/// The views of `ids` (not collapsed), for the response of an action.
pub(crate) async fn views(
    tx: &mut Tx,
    principal: &Principal,
    ids: &[Uuid],
) -> Result<Vec<ListRow>, ShellError> {
    let mut qb = QueryBuilder::<Postgres>::new("");
    push_view(&mut qb, principal, &Scope::Ids(ids), false)?;
    qb.push(", page AS (SELECT v.id, v.group_count FROM v) ");
    push_wide(&mut qb, principal, false, "v.created_at DESC, v.id DESC")?;
    qb.build_query_as::<ListRow>()
        .fetch_all(&mut **tx)
        .await
        .map_err(internal)
}

/// A row of a digest section: what the email shows and what its safety checks need.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct DigestRow {
    pub id: Uuid,
    pub type_id: String,
    pub class: String,
    pub title: String,
    pub subject_ref: Option<String>,
    pub subject_id: Option<Uuid>,
}

/// The collapsed rows of `tab` for the digest, in the tab's order, at most `cap`: the same view
/// and read rule as the Inbox list (`push_view`, `rn = 1`). `unseen_only` keeps the rows whose
/// representative is unseen; only rows of `allowed_types` are returned (an empty list: none).
pub(crate) async fn digest_rows(
    tx: &mut Tx,
    principal: &Principal,
    tab: Tab,
    unseen_only: bool,
    allowed_types: &[String],
    cap: i64,
) -> Result<Vec<DigestRow>, ShellError> {
    require_read(principal)?;
    let mut qb = QueryBuilder::<Postgres>::new("");
    push_view(&mut qb, principal, &Scope::Tab(tab), tab.collapses())?;
    qb.push(", page AS (SELECT v.id FROM v WHERE v.rn = 1");
    if unseen_only {
        qb.push(" AND v.seen_at IS NULL");
    }
    qb.push(" AND v.type_id = ANY(");
    qb.push_bind(allowed_types.to_vec());
    qb.push(format!(") ORDER BY {} LIMIT ", order_by(keys(tab))));
    qb.push_bind(cap);
    qb.push(format!(
        ") SELECT v.id, v.type_id, v.class, v.title, v.subject_ref, v.subject_id \
         FROM page JOIN shell.inbox_item v ON v.id = page.id ORDER BY {}",
        order_by(keys(tab))
    ));
    qb.build_query_as::<DigestRow>()
        .fetch_all(&mut **tx)
        .await
        .map_err(internal)
}

/// The counts of the tabs (collapsed rows) and the unread ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Counts {
    pub all: i64,
    pub needs_action: i64,
    pub mentions: i64,
    pub review: i64,
    pub done: i64,
    pub snoozed: i64,
    pub unread: i64,
}

/// The counts, under the read rule: one statement. Done and Snoozed do not collapse, so they are
/// plain counts; the open set is read once, narrow, with one window per tab (a tab's groups are
/// the groups of its own rows) and unread counts the newest row of each open group.
pub(crate) async fn counts(tx: &mut Tx, principal: &Principal) -> Result<Counts, ShellError> {
    require_read(principal)?;
    const NEEDS_ACTION: &str =
        "i.class IN ('review_request', 'action_item', 'decision_due', 'alert')";
    const MENTIONS: &str = "i.class IN ('assignment', 'mention')";
    const REVIEW: &str = "i.class = 'review_request'";
    let gk = "COALESCE(i.group_key, i.id::text)";
    let window = |flag: &str| {
        format!(
            "row_number() OVER (PARTITION BY {gk}, ({flag}) ORDER BY i.created_at DESC, i.id DESC)"
        )
    };
    let mut qb = QueryBuilder::<Postgres>::new("SELECT (");
    push_scan(&mut qb, principal, "count(*)", |qb| {
        qb.push("i.state IN ('done', 'resolved')");
    })?;
    qb.push("), (");
    push_scan(&mut qb, principal, "count(*)", |qb| {
        qb.push("i.state = 'snoozed'");
    })?;
    qb.push(
        "), o.all_open, o.needs_action, o.mentions, o.review, o.unread FROM (SELECT \
         count(*) FILTER (WHERE w.rn_all = 1) AS all_open, \
         count(*) FILTER (WHERE w.in_na AND w.rn_na = 1) AS needs_action, \
         count(*) FILTER (WHERE w.in_mentions AND w.rn_mentions = 1) AS mentions, \
         count(*) FILTER (WHERE w.in_review AND w.rn_review = 1) AS review, \
         count(*) FILTER (WHERE w.rn_all = 1 AND w.seen_at IS NULL) AS unread FROM (",
    );
    push_scan(
        &mut qb,
        principal,
        &format!(
            "i.seen_at, ({NEEDS_ACTION}) AS in_na, ({MENTIONS}) AS in_mentions, \
             ({REVIEW}) AS in_review, \
             row_number() OVER (PARTITION BY {gk} ORDER BY i.created_at DESC, i.id DESC) AS rn_all, \
             {} AS rn_na, {} AS rn_mentions, {} AS rn_review",
            window(NEEDS_ACTION),
            window(MENTIONS),
            window(REVIEW),
        ),
        |qb| {
            qb.push("i.state = 'open'");
        },
    )?;
    qb.push(") w) o");
    let row = qb.build().fetch_one(&mut **tx).await.map_err(internal)?;
    let get = |i: usize| sqlx::Row::get::<i64, _>(&row, i);
    Ok(Counts {
        done: get(0),
        snoozed: get(1),
        all: get(2),
        needs_action: get(3),
        mentions: get(4),
        review: get(5),
        unread: get(6),
    })
}

/// The ids of the open and snoozed items of the caller's visible groups `group_keys`.
pub(crate) async fn group_members(
    tx: &mut Tx,
    principal: &Principal,
    group_keys: &[String],
) -> Result<Vec<(String, Uuid)>, ShellError> {
    let mut qb =
        QueryBuilder::<Postgres>::new("SELECT i.group_key, i.id FROM shell.inbox_item i WHERE ");
    push_visible(&mut qb, principal)?;
    qb.push(" AND i.state IN ('open', 'snoozed') AND i.group_key = ANY(");
    qb.push_bind(group_keys.to_vec());
    qb.push(") ORDER BY i.id");
    let rows: Vec<(String, Uuid)> = qb
        .build_query_as()
        .fetch_all(&mut **tx)
        .await
        .map_err(internal)?;
    Ok(rows)
}

/// Locks the visible items among `ids` (the read rule and `FOR UPDATE` in one statement) and
/// returns them, in id order. Fewer rows than ids means some are unknown or not visible.
pub(crate) async fn lock_visible(
    tx: &mut Tx,
    principal: &Principal,
    ids: &[Uuid],
) -> Result<Vec<super::model::ItemRow>, ShellError> {
    let mut qb = QueryBuilder::<Postgres>::new(format!(
        "SELECT {} FROM shell.inbox_item i WHERE i.id = ANY(",
        super::model::ITEM_COLUMNS
    ));
    qb.push_bind(ids.to_vec());
    qb.push(") AND ");
    push_visible(&mut qb, principal)?;
    qb.push(" ORDER BY i.id FOR UPDATE OF i");
    qb.build_query_as()
        .fetch_all(&mut **tx)
        .await
        .map_err(internal)
}
