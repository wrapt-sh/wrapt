//! Plain data the write API takes and returns (plan section 5.1), and the input validation that
//! goes with it.

use uuid::Uuid;
use wrapt_core::principal::DataClass;
use wrapt_core::refs::{Anchor, ChildKey, ExternalRef, HumanKey, Prefix};
use wrapt_core::time::Timestamp;

use crate::{Acl, GraphError};

/// A new keyed entity.
#[derive(Debug, Clone)]
pub struct NewEntity {
    /// The id the module uses for its own row too.
    pub id: Uuid,
    /// The key prefix; the transaction's schema must own it.
    pub prefix: Prefix,
    /// The title shown in chips and backlinks, 1 to 500 characters after trimming.
    pub title: String,
    /// The module's state label for the chip, `[a-z][a-z0-9_]{0,31}`.
    pub chip_state: Option<String>,
    /// Who can see it.
    pub acl: Acl,
}

/// A new child entity (`L-3/run-42`).
#[derive(Debug, Clone)]
pub struct NewChild {
    /// The id the module uses for its own row too.
    pub id: Uuid,
    /// The parent entity (a keyed entity, active or archived).
    pub parent: Uuid,
    /// The child kind, registered for the parent's prefix.
    pub kind: String,
    /// The title, as for [`NewEntity`].
    pub title: String,
    /// The chip state, as for [`NewEntity`].
    pub chip_state: Option<String>,
    /// Who can see it; normally the parent's ACL.
    pub acl: Acl,
}

/// A new external entity (`stripe:acme:cus_123`).
#[derive(Debug, Clone)]
pub struct NewExternal {
    /// The id the module uses for its own row too.
    pub id: Uuid,
    /// The external key; its namespace must be registered by the transaction's schema.
    pub external: ExternalRef,
    /// The title, as for [`NewEntity`].
    pub title: String,
    /// The chip state, as for [`NewEntity`].
    pub chip_state: Option<String>,
    /// Who can see it.
    pub acl: Acl,
}

/// A change to the registry columns of an entity; `None` leaves a column alone.
#[derive(Debug, Clone, Default)]
pub struct EntityMetaPatch {
    /// A new title.
    pub title: Option<String>,
    /// A new chip state; `Some(None)` clears it.
    pub chip_state: Option<Option<String>>,
    /// A new ACL (visibility, principals and data class together).
    pub acl: Option<Acl>,
}

/// The lifecycle state of an entity (`graph.entity.state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EntityState {
    /// Live.
    Active,
    /// Live but put away; links stay visible.
    Archived,
    /// In the trash; links are kept but hidden.
    Deleted,
    /// Merged into another entity.
    Merged,
    /// Erased for privacy; a tombstone.
    Erased,
    /// Purged; a tombstone that cannot be restored.
    Purged,
}

impl EntityState {
    /// The stored value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Archived => "archived",
            Self::Deleted => "deleted",
            Self::Merged => "merged",
            Self::Erased => "erased",
            Self::Purged => "purged",
        }
    }

    /// Reads the stored value.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "active" => Some(Self::Active),
            "archived" => Some(Self::Archived),
            "deleted" => Some(Self::Deleted),
            "merged" => Some(Self::Merged),
            "erased" => Some(Self::Erased),
            "purged" => Some(Self::Purged),
            _ => None,
        }
    }

    /// Whether links to the entity may be created (active or archived).
    #[must_use]
    pub const fn is_live(self) -> bool {
        matches!(self, Self::Active | Self::Archived)
    }
}

/// The key of an entity in the registry.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum EntityKey {
    /// A keyed entity (`T-205`).
    Key(HumanKey),
    /// A child entity (`L-3/run-42`).
    Child {
        /// The parent's key.
        parent: HumanKey,
        /// The child's kind and number.
        child: ChildKey,
    },
    /// An external entity (`stripe:acme:cus_123`).
    External(ExternalRef),
}

/// What a module's own table says about one entity, in the registry's terms: the columns
/// `graph.entity` must hold (the consistency job of KR6 compares them).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntityMeta {
    /// The entity id, the same in the module's table and in `graph.entity`.
    pub id: Uuid,
    /// Its key.
    pub key: EntityKey,
    /// Its title.
    pub title: String,
    /// Its chip state.
    pub chip_state: Option<String>,
    /// Who can see it.
    pub acl: Acl,
    /// Its lifecycle state.
    pub state: EntityState,
    /// When the module last changed the row.
    pub updated_at: Timestamp,
}

/// Who put a link there; stored as `user`, `agent` or `system`. The sources `mention:<field>`
/// and `fk:<field>` belong to `sync_mentions` and `set_fk_link`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LinkSource {
    /// A person.
    User,
    /// An agent.
    Agent,
    /// The system.
    System,
}

impl LinkSource {
    /// The stored value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Agent => "agent",
            Self::System => "system",
        }
    }
}

/// A link to create.
#[derive(Debug, Clone)]
pub struct NewLink {
    /// The source entity (for a symmetric kind, either end).
    pub from: Uuid,
    /// The target entity.
    pub to: Uuid,
    /// A registered link kind other than `mentions`.
    pub kind: String,
    /// Who put it there.
    pub source: LinkSource,
    /// A moment or fragment inside the target.
    pub anchor: Option<Anchor>,
}

/// The natural key of a `user`, `agent` or `system` link.
#[derive(Debug, Clone)]
pub struct LinkKey {
    /// The source entity (for a symmetric kind, either end).
    pub from: Uuid,
    /// The target entity.
    pub to: Uuid,
    /// The link kind.
    pub kind: String,
    /// The source.
    pub source: LinkSource,
    /// The anchor.
    pub anchor: Option<Anchor>,
}

/// The stored form of an anchor: the jsonb value and the normalised `anchor_key`.
pub(crate) fn anchor_columns(anchor: Option<&Anchor>) -> (Option<serde_json::Value>, String) {
    match anchor {
        None => (None, String::new()),
        Some(Anchor::Time(secs)) => (Some(serde_json::json!({ "t": secs })), format!("t:{secs}")),
        Some(Anchor::Fragment(f)) => (
            Some(serde_json::json!({ "fragment": f.as_str() })),
            format!("f:{}", f.as_str()),
        ),
    }
}

const MAX_TITLE_CHARS: usize = 500;

/// A title is 1 to 500 characters after trimming; returns the trimmed title.
pub(crate) fn validate_title(title: &str) -> Result<&str, GraphError> {
    let trimmed = title.trim();
    let n = trimmed.chars().count();
    if n == 0 || n > MAX_TITLE_CHARS {
        return Err(GraphError::Invalid(format!(
            "title must be 1 to {MAX_TITLE_CHARS} characters after trimming"
        )));
    }
    Ok(trimmed)
}

/// `[a-z]` followed by up to `max_rest` bytes of `[a-z0-9]` or `extra`.
fn is_name(s: &str, max_rest: usize, extra: &[u8]) -> bool {
    let b = s.as_bytes();
    b.first().is_some_and(u8::is_ascii_lowercase)
        && b.len() <= max_rest + 1
        && b[1..]
            .iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || extra.contains(c))
}

/// A chip state is `[a-z][a-z0-9_]{0,31}`.
pub(crate) fn validate_chip_state(s: &str) -> Result<(), GraphError> {
    if is_name(s, 31, b"_") {
        Ok(())
    } else {
        Err(GraphError::Invalid(
            "chip state must match [a-z][a-z0-9_]{0,31}".into(),
        ))
    }
}

/// A field name (`mention:<field>`, `fk:<field>`) is `[a-z][a-z0-9_.:-]{0,99}`.
pub(crate) fn validate_field(s: &str) -> Result<(), GraphError> {
    if is_name(s, 99, b"_.:-") {
        Ok(())
    } else {
        Err(GraphError::Invalid(
            "field name must match [a-z][a-z0-9_.:-]{0,99}".into(),
        ))
    }
}

/// The parts of an [`Acl`] after validation, ready to bind: principals sorted and de-duplicated.
pub(crate) struct AclColumns {
    pub visibility: &'static str,
    pub principals: Vec<Uuid>,
    pub data_class: Option<DataClass>,
}

pub(crate) fn acl_columns(acl: &Acl) -> AclColumns {
    let mut principals = acl.principals.clone();
    principals.sort_unstable();
    principals.dedup();
    AclColumns {
        visibility: acl.visibility.as_str(),
        principals,
        data_class: acl.data_class,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;
    use wrapt_core::refs::Fragment;

    #[rstest]
    #[case("a", true)]
    #[case("  padded  ", true)]
    #[case("", false)]
    #[case("   \n\t", false)]
    fn titles_are_trimmed_and_non_empty(#[case] t: &str, #[case] ok: bool) {
        assert_eq!(validate_title(t).is_ok(), ok);
        if ok {
            assert_eq!(validate_title(t).unwrap(), t.trim());
        }
    }

    #[test]
    fn titles_are_bounded_in_characters() {
        assert!(validate_title(&"é".repeat(500)).is_ok());
        assert!(validate_title(&"é".repeat(501)).is_err());
        assert!(validate_title(&format!(" {} ", "x".repeat(500))).is_ok());
    }

    #[rstest]
    #[case("open", true)]
    #[case("in_review2", true)]
    #[case("Open", false)]
    #[case("2open", false)]
    #[case("in-review", false)]
    #[case("", false)]
    fn chip_states(#[case] s: &str, #[case] ok: bool) {
        assert_eq!(validate_chip_state(s).is_ok(), ok);
    }

    #[test]
    fn chip_state_length_bound() {
        assert!(validate_chip_state(&format!("a{}", "b".repeat(31))).is_ok());
        assert!(validate_chip_state(&format!("a{}", "b".repeat(32))).is_err());
    }

    #[rstest]
    #[case("owner", true)]
    #[case("comment:0192f3a4-0000-7000-8000-000000000001", true)]
    #[case("origin_task", true)]
    #[case("Owner", false)]
    #[case("a b", false)]
    #[case("", false)]
    fn field_names(#[case] s: &str, #[case] ok: bool) {
        assert_eq!(validate_field(s).is_ok(), ok);
    }

    #[test]
    fn anchors_are_stored_as_json_and_a_key() {
        assert_eq!(anchor_columns(None), (None, String::new()));
        assert_eq!(
            anchor_columns(Some(&Anchor::Time(100))),
            (Some(serde_json::json!({"t": 100})), "t:100".to_owned())
        );
        let f = Anchor::Fragment(Fragment::new("b7f3").unwrap());
        assert_eq!(
            anchor_columns(Some(&f)),
            (
                Some(serde_json::json!({"fragment": "b7f3"})),
                "f:b7f3".to_owned()
            )
        );
    }

    #[test]
    fn states_round_trip() {
        for s in [
            EntityState::Active,
            EntityState::Archived,
            EntityState::Deleted,
            EntityState::Merged,
            EntityState::Erased,
            EntityState::Purged,
        ] {
            assert_eq!(EntityState::parse(s.as_str()), Some(s));
        }
        assert_eq!(EntityState::parse("gone"), None);
        assert!(EntityState::Archived.is_live() && !EntityState::Deleted.is_live());
    }
}
