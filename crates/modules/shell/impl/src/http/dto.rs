//! The Inbox's request and response bodies (plan D8).

use garde::Validate;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::time::Timestamp;
use wrapt_shell_api::{InboxClass, ItemState, Lifecycle, PrimaryAction, Severity};

/// An Inbox item as its recipient sees it.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct InboxItem {
    /// The id.
    pub id: Uuid,
    /// The lifecycle version (the single-item ETag). Read tracking and content updates do not
    /// change it; use it for If-Match or an inverse batch's expected_version.
    pub version: i64,
    /// The registered type, `<module>.<type>`.
    pub type_id: String,
    /// The class (tabs, preferences).
    pub class: InboxClass,
    /// How loud the item is.
    pub severity: Severity,
    /// How the item ends.
    pub lifecycle: Lifecycle,
    /// `open`, `snoozed`, `done` or `resolved`.
    pub state: ItemState,
    /// The title.
    pub title: String,
    /// The Markdown body, up to 2 KB.
    pub body_md: String,
    /// The entity the item is about.
    pub subject_ref: Option<String>,
    /// What produced the item (a run, a job, an event id).
    pub source_ref: Option<String>,
    /// What the main button does.
    pub primary_action: PrimaryAction,
    /// Open items sharing the key collapse into one row of a list.
    pub group_key: Option<String>,
    /// How many open or snoozed items the row stands for (1 when it is not a group).
    pub group_count: i64,
    /// How many further occurrences were folded into this row by the hourly limit; only those
    /// about entities the caller can read.
    pub folded_count: i64,
    /// When it is due.
    pub due_at: Option<Timestamp>,
    /// When a snoozed item returns.
    pub snoozed_until: Option<Timestamp>,
    /// When the recipient saw it; absent while unread.
    pub seen_at: Option<Timestamp>,
    /// Why a resolved item was resolved.
    pub resolved_reason: Option<String>,
    /// Whether this is the single "more" item that stands for items over the hourly limit.
    pub overflow: bool,
    /// Whether the recipient may mark it done (`false`: it ends when its subject changes).
    pub done_allowed: bool,
    /// The kind of actor that caused the item: `user`, `agent`, `integration` or `system`.
    pub actor_kind: String,
    /// The accountable user of that actor.
    pub actor_user_id: Option<Uuid>,
    /// The project the item belongs to; omitted when it has none or when the recipient is not a
    /// member of it (ADR-0112).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<InboxProject>,
    /// The project's id as stored, to resolve `project`; never sent.
    #[serde(skip)]
    #[schema(ignore)]
    pub project_id: Option<Uuid>,
    /// When it was created.
    pub created_at: Timestamp,
    /// When it last changed.
    pub updated_at: Timestamp,
}

/// The title a client shows for an Inbox item's notification (ADR-0116 D9): the person's push
/// title setting applied and any restricted data class redacted by the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct NotificationTitle {
    /// `Wrapt`, the item's title, or `An item in {Module}`.
    pub title: String,
}

/// The project an Inbox item belongs to, as a name chip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct InboxProject {
    /// The project's id.
    pub id: Uuid,
    /// The project's slug.
    pub slug: String,
    /// The project's name.
    pub name: String,
}

/// The tab of a list.
#[derive(Debug, Clone, Copy, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum InboxTab {
    /// Every open item.
    All,
    /// Open review requests, action items, decisions due and alerts.
    NeedsAction,
    /// Open assignments and mentions.
    Mentions,
    /// Open review requests.
    Review,
    /// Done or resolved items.
    Done,
    /// Snoozed items.
    Snoozed,
}

/// The counts of the tabs and of the unread items.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
pub struct InboxCounts {
    /// Rows of the `all` tab (groups collapsed).
    pub all: i64,
    /// Rows of the `needs_action` tab.
    pub needs_action: i64,
    /// Rows of the `mentions` tab.
    pub mentions: i64,
    /// Rows of the `review` tab.
    pub review: i64,
    /// Rows of the `done` tab.
    pub done: i64,
    /// Rows of the `snoozed` tab.
    pub snoozed: i64,
    /// Open, unseen rows in Needs action and Mentions.
    pub unread: i64,
}

/// The body of `POST /api/v1/inbox/items/{id}:snooze`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SnoozeBody {
    /// When the item returns: in the future and within 90 days.
    #[garde(skip)]
    pub until: Timestamp,
}

/// What a batch does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum BatchAction {
    /// Mark done.
    Done,
    /// Snooze until `until`.
    Snooze,
    /// Mark unread.
    Unread,
    /// Mark seen.
    Seen,
    /// Undo done, restoring the item's prior state.
    Reopen,
    /// Undo snooze, restoring the item's prior state.
    Unsnooze,
}

/// A concrete inverse target and the lifecycle version the caller saw.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ExpectedItem {
    /// The item's id.
    pub id: Uuid,
    /// Its expected lifecycle version; a mismatch refuses the whole batch with 412.
    pub expected_version: i64,
}

/// A sent array must be non-null. `default` handles absence, while this preserves a sent empty
/// array as `Some(vec![])` so action-specific forbidden-field checks cannot lose its presence.
fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

/// The body of `POST /api/v1/inbox/items:batchUpdate`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct BatchBody {
    /// Items to change.
    #[serde(default, deserialize_with = "present")]
    #[garde(length(max = 1000))]
    #[schema(nullable = false)]
    pub ids: Option<Vec<Uuid>>,
    /// Groups to change: every open or snoozed item of the group that the caller can see.
    #[serde(default, deserialize_with = "present")]
    #[garde(length(max = 200), inner(inner(length(chars, min = 1, max = 300))))]
    #[schema(nullable = false)]
    pub group_keys: Option<Vec<String>>,
    /// Concrete targets, required for reopen and unsnooze only: 1 to 200 distinct ids (agents 20).
    #[serde(default, deserialize_with = "present")]
    #[garde(skip)]
    #[schema(nullable = false)]
    pub items: Option<Vec<ExpectedItem>>,
    /// What to do.
    #[garde(skip)]
    pub action: BatchAction,
    /// When snoozed items return (for `snooze`).
    #[serde(default, deserialize_with = "wrapt_http::merge_patch::double_option")]
    #[garde(skip)]
    #[schema(value_type = Option<Timestamp>)]
    pub until: Option<Option<Timestamp>>,
}

/// The requested items and lifecycle changes of a batch.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct BatchResult {
    /// All requested items, including no-ops, as the caller sees them now.
    pub items: Vec<InboxItem>,
    /// Ids whose state or snoozed_until this request changed, decided in the transaction.
    /// Read tracking and no-ops list nothing; idempotent replays return the stored list.
    pub changed: Vec<Uuid>,
}

/// A comment. A deleted comment keeps its place with an empty body.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct CommentDto {
    /// The id.
    pub id: Uuid,
    /// The commented entity.
    pub subject_ref: String,
    /// The id of the commented entity.
    pub subject_id: Uuid,
    /// The root comment this one replies to; replies are one level deep.
    pub parent_id: Option<Uuid>,
    /// An ADR-0008 anchor inside the subject, if any.
    #[schema(value_type = Option<Object>)]
    pub anchor: Option<serde_json::Value>,
    /// The Markdown body; empty when deleted.
    pub body_md: String,
    /// The author (the accountable user when an agent wrote it).
    pub author_user_id: Uuid,
    /// The agent that wrote it for the author, if one did.
    #[schema(value_type = Option<Object>)]
    pub author_via: Option<serde_json::Value>,
    /// The optimistic-concurrency version (the `ETag` of an update).
    pub version: i64,
    /// When it was written.
    pub created_at: Timestamp,
    /// When it was last edited.
    pub edited_at: Option<Timestamp>,
    /// When it was deleted.
    pub deleted_at: Option<Timestamp>,
    /// When the thread this root comment starts was closed; null while open.
    pub resolved_at: Option<Timestamp>,
    /// Who closed it.
    pub resolved_by: Option<Uuid>,
}

/// The two forms of a comment anchor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(untagged)]
pub enum CommentAnchorSchema {
    /// An item of the subject.
    Item(CommentAnchorItem),
    /// A point in the subject's coordinates.
    Point(CommentAnchorPoint),
}

/// An item anchor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CommentAnchorItem {
    /// The item id (1 to 32 characters of letters, digits, `_` and `-`).
    pub item: String,
}

/// A point anchor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CommentAnchorPoint {
    /// The horizontal coordinate.
    pub x: f64,
    /// The vertical coordinate.
    pub y: f64,
}

impl From<wrapt_shell_api::Comment> for CommentDto {
    fn from(c: wrapt_shell_api::Comment) -> Self {
        Self {
            id: c.id.as_uuid(),
            subject_ref: c.subject_ref.to_string(),
            subject_id: c.subject_id,
            parent_id: c.parent_id.map(|p| p.as_uuid()),
            anchor: c.anchor,
            body_md: c.body_md,
            author_user_id: c.author_user_id.as_uuid(),
            author_via: c.author_via,
            version: c.version.get(),
            created_at: c.created_at,
            edited_at: c.edited_at,
            deleted_at: c.deleted_at,
            resolved_at: c.resolved_at,
            resolved_by: c.resolved_by.map(|u| u.as_uuid()),
        }
    }
}

/// The body of `POST /api/v1/comments`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateCommentBody {
    /// The entity to comment on, such as `T-205`.
    #[garde(length(chars, min = 1, max = 300))]
    pub subject: String,
    /// The comment to reply to; a reply to a reply attaches to the root of its thread.
    #[serde(default)]
    #[garde(skip)]
    pub parent_id: Option<Uuid>,
    /// The Markdown body, up to 64 KB. `@handle` mentions people and `[[REF]]` links entities.
    #[garde(length(bytes, min = 1, max = 65536))]
    pub body_md: String,
    /// Where in the subject the comment is anchored: `{"item": "<id>"}` or a point
    /// `{"x": n, "y": n}`. Only a root comment carries one.
    #[serde(default)]
    #[schema(value_type = Option<CommentAnchorSchema>)]
    #[garde(skip)]
    pub anchor: Option<wrapt_shell_api::CommentAnchor>,
}

/// The body of `PATCH /api/v1/comments/{id}` (an RFC 7396 merge patch of the one editable
/// field).
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateCommentBody {
    /// The new Markdown body.
    #[garde(length(bytes, min = 1, max = 65536))]
    pub body_md: String,
    /// The version read, as an alternative to `If-Match`.
    #[serde(default)]
    #[schema(value_type = Option<i64>)]
    #[garde(skip)]
    pub expected_version: Option<wrapt_core::Version>,
}

/// A saved view of a collection.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct SavedViewDto {
    /// The id.
    pub id: Uuid,
    /// The collection it applies to, such as `tasks`.
    pub collection: String,
    /// Whose view it is.
    pub owner_id: Uuid,
    /// Whether members and admins see it too (guests never do).
    pub shared: bool,
    /// The name, 1 to 120 characters.
    pub name: String,
    /// The query, in ADR-0004's `QueryRequest` shape.
    #[schema(value_type = Object)]
    pub query: serde_json::Value,
    /// How the screen shows it (columns, grouping), up to 16 KB; opaque to the server.
    #[schema(value_type = Object)]
    pub layout: serde_json::Value,
    /// The order within the collection's views, ascending.
    pub rank: i64,
    /// The version (the `ETag`).
    pub version: i64,
    /// When it was created.
    pub created_at: Timestamp,
    /// When it last changed.
    pub updated_at: Timestamp,
}

impl From<crate::views::ViewRow> for SavedViewDto {
    fn from(v: crate::views::ViewRow) -> Self {
        Self {
            id: v.id,
            collection: v.collection,
            owner_id: v.owner_id,
            shared: v.shared,
            name: v.name,
            query: v.query,
            layout: v.layout,
            rank: v.rank,
            version: v.version.get(),
            created_at: v.created_at,
            updated_at: v.updated_at,
        }
    }
}

fn valid_collection(value: &str, _: &()) -> garde::Result {
    if crate::views::collection_is_valid(value) {
        Ok(())
    } else {
        Err(garde::Error::new("expected [a-z][a-z0-9_]{0,63}"))
    }
}

fn valid_name(value: &str, _: &()) -> garde::Result {
    let n = value.trim().chars().count();
    if (1..=120).contains(&n) {
        Ok(())
    } else {
        Err(garde::Error::new("expected 1 to 120 characters"))
    }
}

fn valid_opt_name(value: &Option<String>, ctx: &()) -> garde::Result {
    value.as_deref().map_or(Ok(()), |v| valid_name(v, ctx))
}

fn valid_query(value: &serde_json::Value, _: &()) -> garde::Result {
    if crate::views::query_is_valid(value) {
        Ok(())
    } else {
        Err(garde::Error::new("expected a QueryRequest object"))
    }
}

/// A `query` fragment of a merge patch: an object. The merged result is validated as a
/// `QueryRequest` by the service, once it is applied to the stored query.
fn valid_opt_query(value: &Option<serde_json::Value>, _: &()) -> garde::Result {
    match value {
        Some(v) if !v.is_object() => Err(garde::Error::new("expected an object")),
        _ => Ok(()),
    }
}

fn valid_opt_layout(value: &Option<serde_json::Value>, _: &()) -> garde::Result {
    match value {
        Some(v) if !crate::views::layout_is_valid(v) => {
            Err(garde::Error::new("expected an object of at most 16 KB"))
        }
        _ => Ok(()),
    }
}

/// The body of `POST /api/v1/views`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateViewBody {
    /// The collection the view applies to: `[a-z][a-z0-9_]{0,63}`.
    #[garde(custom(valid_collection))]
    pub collection: String,
    /// The name, 1 to 120 characters.
    #[garde(custom(valid_name))]
    pub name: String,
    /// The query, in ADR-0004's `QueryRequest` shape.
    #[schema(value_type = Object)]
    #[garde(custom(valid_query))]
    pub query: serde_json::Value,
    /// How the screen shows it, an object of at most 16 KB (default `{}`).
    #[serde(default)]
    #[schema(value_type = Option<Object>)]
    #[garde(custom(valid_opt_layout))]
    pub layout: Option<serde_json::Value>,
    /// Whether members and admins see it (default false).
    #[serde(default)]
    #[garde(skip)]
    pub shared: Option<bool>,
    /// The order within the collection's views (default 0).
    #[serde(default)]
    #[garde(skip)]
    pub rank: Option<i64>,
}

/// The body of `PATCH /api/v1/views/{id}` (an RFC 7396 merge patch): an absent member keeps its
/// value.
#[derive(Debug, Clone, Default, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateViewBody {
    /// A new name.
    #[serde(default)]
    #[garde(custom(valid_opt_name))]
    pub name: Option<String>,
    /// A new query.
    #[serde(default)]
    #[schema(value_type = Option<Object>)]
    #[garde(custom(valid_opt_query))]
    pub query: Option<serde_json::Value>,
    /// A new layout.
    #[serde(default)]
    #[schema(value_type = Option<Object>)]
    #[garde(custom(valid_opt_layout))]
    pub layout: Option<serde_json::Value>,
    /// Share or unshare.
    #[serde(default)]
    #[garde(skip)]
    pub shared: Option<bool>,
    /// A new rank.
    #[serde(default)]
    #[garde(skip)]
    pub rank: Option<i64>,
    /// The version read, as an alternative to `If-Match`.
    #[serde(default)]
    #[schema(value_type = Option<i64>)]
    #[garde(skip)]
    pub expected_version: Option<wrapt_core::Version>,
}

/// The body of `PATCH /api/v1/me/preferences` (an RFC 7396 merge patch). An absent member keeps
/// its value; `null` clears `time_zone` and `quiet_hours`; inside `notifications`, `null`
/// removes one channel choice.
#[derive(Debug, Clone, Default, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PreferencesPatchBody {
    /// `system`, `light` or `dark`.
    #[serde(default)]
    #[schema(value_type = Option<crate::prefs::Theme>)]
    #[garde(skip)]
    pub theme: Option<String>,
    /// Whether single-key shortcuts are on.
    #[serde(default)]
    #[garde(skip)]
    pub single_key_shortcuts: Option<bool>,
    /// An IANA time zone, or `null` for the identity's.
    #[serde(default, deserialize_with = "wrapt_http::merge_patch::double_option")]
    #[schema(value_type = Option<String>)]
    #[garde(skip)]
    pub time_zone: Option<Option<String>>,
    /// ISO weekdays that are working days, 1 (Monday) to 7.
    #[serde(default)]
    #[schema(value_type = Option<Vec<u8>>)]
    #[garde(skip)]
    pub working_days: Option<Vec<i64>>,
    /// When the email digest goes out, `HH:MM`.
    #[serde(default)]
    #[garde(skip)]
    pub digest_time: Option<String>,
    /// `{start, end}` as `HH:MM`, or `null` for none.
    #[serde(default, deserialize_with = "wrapt_http::merge_patch::double_option")]
    #[schema(value_type = Option<crate::prefs::QuietHours>)]
    #[garde(skip)]
    pub quiet_hours: Option<Option<serde_json::Value>>,
    /// Deprecated (home-launchpad HL1): recent items are recorded on the server through
    /// `POST /api/v1/me/visits`; this member is still stored and is removed after one release.
    /// The references opened most recently, at most 50, canonical.
    #[serde(default)]
    #[schema(deprecated)]
    #[garde(skip)]
    pub recent_refs: Option<Vec<String>>,
    /// `{class or type id: {channel: on}}`, the channel being `in_app`, `email_immediate`,
    /// `email_digest`, `push` or `slack`; an inner `null` removes a choice; in-app cannot be
    /// turned off.
    #[serde(default)]
    #[schema(value_type = Option<std::collections::HashMap<String, std::collections::HashMap<String, Option<bool>>>>)]
    #[garde(skip)]
    pub notifications: Option<
        std::collections::BTreeMap<String, std::collections::BTreeMap<String, Option<bool>>>,
    >,
    /// The version read, as an alternative to `If-Match`.
    #[serde(default)]
    #[schema(value_type = Option<i64>)]
    #[garde(skip)]
    pub expected_version: Option<wrapt_core::Version>,
}

fn valid_metric_name(value: &str, _: &()) -> garde::Result {
    if crate::rum::NAMES.contains(&value) {
        Ok(())
    } else {
        Err(garde::Error::new("expected LCP, INP, CLS, FCP or TTFB"))
    }
}

fn valid_metric_value(value: &f64, _: &()) -> garde::Result {
    if value.is_finite() && (0.0..=crate::rum::MAX_VALUE).contains(value) {
        Ok(())
    } else {
        Err(garde::Error::new("expected a number from 0 to 1e9"))
    }
}

fn valid_rating(value: &Option<String>, _: &()) -> garde::Result {
    match value {
        Some(v) if !crate::rum::RATINGS.contains(&v.as_str()) => Err(garde::Error::new(
            "expected good, needs-improvement or poor",
        )),
        _ => Ok(()),
    }
}

/// One Web Vital.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RumMetric {
    /// `LCP`, `INP`, `CLS`, `FCP` or `TTFB`.
    #[garde(custom(valid_metric_name))]
    pub name: String,
    /// Milliseconds (CLS is unitless).
    #[garde(custom(valid_metric_value))]
    pub value: f64,
    /// `good`, `needs-improvement` or `poor`.
    #[serde(default)]
    #[garde(custom(valid_rating))]
    pub rating: Option<String>,
    /// The route template the page was on, such as `/tasks/{key}`.
    #[garde(length(chars, min = 1, max = 200))]
    pub route: String,
}

/// The body of `POST /api/v1/rum`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RumBody {
    /// One to twenty metrics.
    #[garde(length(min = 1, max = 20), dive)]
    pub metrics: Vec<RumMetric>,
}

/// The body of `POST /onboarding/steps/{id}:tick`.
#[derive(Debug, Clone, Copy, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct OnboardingTickBody {
    /// `true` (the default) records the step as done, `false` clears it.
    #[garde(skip)]
    pub done: Option<bool>,
}

/// The body of `PATCH /admin/onboarding/steps/{id}`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct OnboardingPolicyBody {
    /// `required`, `optional` or `off`; any other value is a 422.
    #[garde(skip)]
    #[schema(value_type = crate::onboarding::StepPolicy)]
    pub policy: String,
}

/// The steps an admin sets the policy of.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct OnboardingStepsList {
    /// Every registered step, in checklist order.
    pub items: Vec<crate::onboarding::OnboardingStepAdminView>,
}

/// The body of `POST /api/v1/me/push-subscriptions`: what the browser's `PushSubscription`
/// gives, in base64url, and the key the browser subscribed with.
#[derive(Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PushSubscriptionBody {
    /// The push service endpoint: `https`, a DNS name, at most 2048 bytes.
    #[garde(length(min = 1, max = 2048))]
    pub endpoint: String,
    /// The browser's P-256 public key (`getKey("p256dh")`), 65 bytes, base64url.
    #[garde(length(min = 1, max = 128))]
    pub p256dh: String,
    /// The browser's auth secret (`getKey("auth")`), 16 bytes, base64url.
    #[garde(length(min = 1, max = 64))]
    pub auth: String,
    /// A label for the device, for example "Firefox on Linux" (at most 200 characters).
    #[serde(default)]
    #[garde(inner(length(max = 400)))]
    pub user_agent: Option<String>,
    /// The `applicationServerKey` the browser subscribed with: the `vapid_public_key` of
    /// `GET /me/push-config`, 65 bytes, base64url.
    #[garde(length(min = 1, max = 128))]
    pub vapid_public_key: String,
}

impl std::fmt::Debug for PushSubscriptionBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The endpoint and the keys are credentials.
        f.debug_struct("PushSubscriptionBody")
            .field("user_agent", &self.user_agent)
            .finish_non_exhaustive()
    }
}

/// The body of `POST /api/v1/me/push-subscriptions:remove`.
#[derive(Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PushRemoveBody {
    /// The endpoint of the registration to remove.
    #[garde(length(max = 2048))]
    pub endpoint: String,
}

impl std::fmt::Debug for PushRemoveBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PushRemoveBody").finish_non_exhaustive()
    }
}

/// A registered subscription. It never carries the endpoint or the keys.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PushSubscriptionDto {
    /// The registration's id.
    pub id: Uuid,
}

/// The push configuration of the signed-in person.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PushConfigDto {
    /// The instance's public VAPID key (the browser's `applicationServerKey`), 65 bytes,
    /// base64url.
    pub vapid_public_key: String,
    /// Whether push is on for the person: set by subscribing a device.
    pub enabled: bool,
    /// What a push shows as its title: `generic` ("Wrapt") or `item` (the item's title,
    /// unless it is restricted).
    pub title: String,
}

/// The body of `PATCH /api/v1/me/push-config` (an RFC 7396 merge patch).
#[derive(Debug, Clone, Default, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PushConfigPatchBody {
    /// `generic` or `item`.
    #[serde(default)]
    #[garde(skip)]
    pub title: Option<String>,
}

/// The setup steps (OS6c).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct SetupStepsList {
    /// Every visible step, in order.
    pub items: Vec<crate::setup::SetupStepView>,
}

/// The setup presets (OS6c).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct PresetsList {
    /// The presets, in listing order.
    pub items: Vec<crate::setup::PresetView>,
}

/// The body of `POST /api/v1/me/visits`: the entity the caller opened.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct VisitBody {
    /// A key reference (ADR-0008) such as `T-205` or `L-3/run-42`; an anchor is dropped. An
    /// external reference (`stripe:…`) is refused.
    #[serde(rename = "ref")]
    #[schema(example = "T-205")]
    // Checked by the handler, so the error points at `/ref`.
    #[garde(skip)]
    pub reference: String,
}

/// One recent item: the entity's canonical reference and when the caller last opened it. The
/// title is not stored: resolve the reference (`GET /api/v1/refs:resolve`), which applies access.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct Visit {
    /// The canonical reference, such as `T-205` or `L-3/run-42`.
    #[serde(rename = "ref")]
    pub reference: String,
    /// When the caller last opened it.
    pub visited_at: Timestamp,
}

/// The caller's recent items, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct VisitList {
    /// Newest first.
    pub items: Vec<Visit>,
}
