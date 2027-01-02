//! The comments contract (ADR-0090 "Comments").

use std::collections::BTreeMap;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::refs::Ref;
use wrapt_core::time::Timestamp;
use wrapt_core::{Ctx, Version, id};

use crate::error::ShellError;
use crate::proposals::Target;

id!(
    /// Id of a comment (`shell.comment`).
    pub CommentId
);

/// A comment. A deleted comment keeps its place with an empty body.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Comment {
    /// The id.
    pub id: CommentId,
    /// The commented entity.
    pub subject_ref: Ref,
    /// The id of the commented entity (for authorization of replays and links).
    pub subject_id: Uuid,
    /// The root comment this one replies to; replies are one level deep.
    pub parent_id: Option<CommentId>,
    /// An ADR-0008 anchor inside the subject (`#b7f3`, `@01:40`), if any.
    pub anchor: Option<serde_json::Value>,
    /// The Markdown body; empty when deleted.
    pub body_md: String,
    /// The author.
    pub author_user_id: UserId,
    /// The agent that wrote it for the author, if one did.
    pub author_via: Option<serde_json::Value>,
    /// The optimistic-concurrency version.
    pub version: Version,
    /// When it was written.
    pub created_at: Timestamp,
    /// When it was last edited.
    pub edited_at: Option<Timestamp>,
    /// When it was deleted.
    pub deleted_at: Option<Timestamp>,
    /// When the thread this comment roots was closed; only roots are ever closed.
    pub resolved_at: Option<Timestamp>,
    /// Who closed it.
    pub resolved_by: Option<UserId>,
}

/// Where in the subject a comment is anchored (ADR-0008 anchors, extended with a point for
/// canvases). Serialised as the object `{"item":"<id>"}` for an item, or `{"x":n,"y":n}` for a point.
#[derive(Debug, Clone, PartialEq)]
pub enum CommentAnchor {
    /// An item of the subject, by id (1 to 32 characters of `A-Z a-z 0-9 _ -`).
    Item(String),
    /// A point in the subject's own coordinates (finite numbers).
    Point {
        /// The horizontal coordinate.
        x: f64,
        /// The vertical coordinate.
        y: f64,
    },
}

/// The longest item id of an anchor.
pub const MAX_ANCHOR_ID_CHARS: usize = 32;

impl CommentAnchor {
    /// Checks the anchor.
    ///
    /// # Errors
    /// [`ShellError::Invalid`] for an item id that is empty, longer than 32 characters or has
    /// characters outside `A-Z a-z 0-9 _ -`, or a coordinate that is not finite.
    pub fn validate(&self) -> Result<(), ShellError> {
        match self {
            Self::Item(id) => {
                let ok = !id.is_empty()
                    && id.chars().count() <= MAX_ANCHOR_ID_CHARS
                    && id
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
                if ok {
                    Ok(())
                } else {
                    Err(ShellError::Invalid(
                        "the anchor item id must be 1 to 32 characters of letters, digits, `_` and `-`"
                            .to_owned(),
                    ))
                }
            }
            Self::Point { x, y } => {
                if x.is_finite() && y.is_finite() {
                    Ok(())
                } else {
                    Err(ShellError::Invalid(
                        "the anchor point must have finite coordinates".to_owned(),
                    ))
                }
            }
        }
    }

    /// The stored JSON form.
    #[must_use]
    pub fn to_value(&self) -> serde_json::Value {
        match self {
            Self::Item(id) => serde_json::json!({ "item": id }),
            Self::Point { x, y } => serde_json::json!({ "x": x, "y": y }),
        }
    }
}

impl Serialize for CommentAnchor {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_value().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for CommentAnchor {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged, deny_unknown_fields)]
        enum Shape {
            Item { item: String },
            Point { x: f64, y: f64 },
        }
        match Shape::deserialize(deserializer) {
            Ok(Shape::Item { item }) => Ok(Self::Item(item)),
            Ok(Shape::Point { x, y }) => Ok(Self::Point { x, y }),
            Err(_) => Err(serde::de::Error::custom(
                "an anchor is {\"item\": \"<id>\"} or {\"x\": n, \"y\": n}",
            )),
        }
    }
}

/// A comment to write.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewComment {
    /// The entity to comment on.
    pub subject: Ref,
    /// The comment to reply to; a reply to a reply attaches to the root.
    pub parent_id: Option<CommentId>,
    /// The Markdown body.
    pub body_md: String,
    /// Where in the subject the comment is anchored; only a root comment carries one (a reply
    /// joins its root's thread).
    #[serde(default)]
    pub anchor: Option<CommentAnchor>,
}

/// One page of a thread, oldest first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommentPage {
    /// The comments, replies inline with their `parent_id`.
    pub comments: Vec<Comment>,
    /// The cursor of the next page, if there is one.
    pub next: Option<String>,
}

/// Reads and writes comments on behalf of `cx`.
#[wrapt_core::contract]
#[async_trait]
pub trait CommentService: Send + Sync {
    /// The comments on `subject` the caller can read, oldest first.
    ///
    /// # Errors
    /// [`ShellError::NotFound`] when the subject is missing or not readable.
    async fn list(
        &self,
        cx: &Ctx,
        subject: &Ref,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<CommentPage, ShellError>;

    /// Writes a comment; mentions become links and Inbox items.
    ///
    /// # Errors
    /// [`ShellError::NotFound`] for an unreadable subject; [`ShellError::Forbidden`] without the
    /// right to comment; [`ShellError::Invalid`] for a bad parent or body.
    async fn create(&self, cx: &Ctx, new: NewComment) -> Result<Comment, ShellError>;

    /// Replaces the body of the caller's own comment.
    ///
    /// # Errors
    /// [`ShellError::Forbidden`] for another author's comment; [`ShellError::VersionConflict`]
    /// when `expected_version` is stale.
    async fn edit(
        &self,
        cx: &Ctx,
        id: CommentId,
        body_md: String,
        expected_version: Option<Version>,
    ) -> Result<Comment, ShellError>;

    /// Deletes a comment: the thread stays, the body is emptied.
    ///
    /// # Errors
    /// [`ShellError::Forbidden`] unless the caller is the author or an admin (never an agent).
    async fn delete(&self, cx: &Ctx, id: CommentId) -> Result<(), ShellError>;

    /// Closes (`resolved = true`) or reopens the thread rooted at `id`. Idempotent: closing a
    /// closed thread keeps who closed it and when. Allowed for whoever may comment on the
    /// subject. Emits `comments.comment.closed` or `.reopened` on a change.
    ///
    /// # Errors
    /// [`ShellError::NotFound`] for an unreadable or deleted comment; [`ShellError::Forbidden`]
    /// without the right to comment; [`ShellError::Invalid`] for a reply.
    async fn resolve(&self, cx: &Ctx, id: CommentId, resolved: bool)
    -> Result<Comment, ShellError>;
}

/// How many comments there are, for a module that shows its parts with them.
#[wrapt_core::contract(remote = "comments")]
#[async_trait]
pub trait CommentCounts: Send + Sync {
    /// How many comments the caller can read on each of the `items` of `subject`
    /// ([`CommentAnchor::Item`]). An item without comments is left out.
    ///
    /// # Errors
    /// [`ShellError::NotFound`] when the subject is missing or not readable.
    async fn counts(
        &self,
        cx: &Ctx,
        subject: &Ref,
        items: &[String],
    ) -> Result<BTreeMap<String, u32>, ShellError>;
}

/// A module's own rule for who may comment on its entities, asked by the comment service after
/// its generic `decide(Comment)` when a comment is created or edited on a subject whose
/// reference carries the prefix the policy is registered for.
#[wrapt_core::contract(remote = "comments-policy")]
#[async_trait]
pub trait CommentPolicy: Send + Sync {
    /// Whether `cx` may comment on `subject` (the subject is readable by `cx`).
    ///
    /// # Errors
    /// [`ShellError::Unavailable`] when the module cannot decide right now.
    async fn may_comment(&self, cx: &Ctx, subject: &Target) -> Result<bool, ShellError>;

    /// The people the module wants told of a new root comment on `subject` besides those the
    /// comment mentions (for a board, its owner). The comment service removes the author and the
    /// mentioned, and names the rest in the event's `subject_recipient_ids`; a module's
    /// describer turns them into an Inbox item. The default tells nobody.
    ///
    /// # Errors
    /// [`ShellError::Unavailable`] when the module cannot say right now.
    async fn recipients_of_new_comment(
        &self,
        _cx: &Ctx,
        _subject: &Target,
    ) -> Result<Vec<UserId>, ShellError> {
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::CommentAnchor;

    #[test]
    fn the_generated_test_makes_anchors() {
        let made = wrapt_core::samples::samples::<Option<CommentAnchor>>().unwrap();
        let item = |a: &Option<_>| matches!(a, Some(CommentAnchor::Item(_)));
        let point = |a: &Option<_>| matches!(a, Some(CommentAnchor::Point { .. }));
        assert!(made.iter().any(item) && made.iter().any(point), "{made:?}");
    }

    #[test]
    fn an_anchor_of_a_newer_program_is_read_and_rest_stays_strict() {
        let item = CommentAnchor::Item("card-1".to_owned());
        let point = CommentAnchor::Point { x: 1.5, y: -2.0 };
        for (sent, anchor) in [
            (json!({"item": "card-1", "side": "left"}), item),
            (json!({"x": 1.5, "y": -2, "z": 3, "page": 1}), point),
        ] {
            let read = wrapt_core::wire::from_value::<CommentAnchor>(sent.clone());
            assert_eq!(read.unwrap(), anchor, "{sent}");
            let error = serde_json::from_value::<CommentAnchor>(sent).unwrap_err();
            assert!(error.to_string().starts_with("an anchor is"), "{error}");
            let own = anchor.to_value();
            assert_eq!(
                serde_json::from_value::<CommentAnchor>(own).unwrap(),
                anchor
            );
        }
        for wrong in [
            json!("card-1"),
            json!({}),
            json!({"item": 1}),
            json!({"x": 1}),
            json!({"x": 1, "y": "2"}),
            json!({"item": "a", "x": 1, "y": 2}),
        ] {
            let error = serde_json::from_value::<CommentAnchor>(wrong).unwrap_err();
            assert!(error.to_string().starts_with("an anchor is"), "{error}");
        }
    }
}
