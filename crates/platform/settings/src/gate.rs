//! Gate evaluation and stable rollout buckets (KR11 D5).

use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use wrapt_core::FieldError;
use wrapt_core::principal::Principal;

use crate::{SettingKind, SettingValue};

/// Maximum number of distinct users in a normalized gate.
pub const MAX_GATE_USERS: usize = 1_000;

/// Maximum number of distinct groups in a normalized gate.
pub const MAX_GATE_GROUPS: usize = 100;

/// A runtime feature gate: everyone, explicit users or groups, or a sticky rollout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Gate {
    /// Enables the gate for every principal, including the system principal.
    #[serde(default)]
    pub all: bool,
    /// Group ids that enable the gate for their members.
    #[serde(default)]
    #[schemars(schema_with = "uuid_list_schema")]
    pub groups: Vec<Uuid>,
    /// Accountable user ids that enable the gate.
    #[serde(default)]
    #[schemars(schema_with = "uuid_list_schema")]
    pub users: Vec<Uuid>,
    /// Sticky rollout percentage, from zero to one hundred inclusive.
    #[serde(default)]
    pub percentage: u8,
}

impl Gate {
    /// Enables the gate for everyone, with empty targeting lists and no rollout.
    #[must_use]
    pub const fn on() -> Self {
        Self {
            all: true,
            groups: Vec::new(),
            users: Vec::new(),
            percentage: 0,
        }
    }

    /// Disables the gate for everyone.
    #[must_use]
    pub const fn off() -> Self {
        Self {
            all: false,
            groups: Vec::new(),
            users: Vec::new(),
            percentage: 0,
        }
    }

    /// Evaluates this gate for the principal's accountable user and groups.
    ///
    /// The system principal sees only [`all`](Self::all), never targeted rollouts.
    #[must_use]
    pub fn is_on(&self, key: &str, principal: &Principal) -> bool {
        if wrapt_authz::is_system(principal) {
            return self.all;
        }
        self.is_on_for(
            key,
            principal.user_id.as_uuid(),
            principal.principal_ids.get(1..).unwrap_or(&[]),
        )
    }

    /// Evaluates this gate for an accountable user and their group ids.
    #[must_use]
    pub fn is_on_for(&self, key: &str, user: Uuid, groups: &[Uuid]) -> bool {
        self.all
            || self.users.contains(&user)
            || groups.iter().any(|group| self.groups.contains(group))
            || bucket(key, user) < u16::from(self.percentage) * 100
    }
}

// The workspace uses schemars without its optional uuid integration. Keep the UUID
// wire schema explicit while deriving the remainder of Gate's schema normally.
fn uuid_list_schema(_: &mut SchemaGenerator) -> Schema {
    schemars::json_schema!({"type": "array", "items": {"type": "string", "format": "uuid"}})
}

impl SettingValue for Gate {
    const KIND: SettingKind = SettingKind::Gate;

    fn check(&self) -> Result<(), Vec<FieldError>> {
        let mut errors = Vec::new();
        if self.percentage > 100 {
            errors.push(FieldError::new(
                "/value/percentage",
                "out_of_range",
                "Percentage must be at most 100",
            ));
        }
        if self.users.len() > MAX_GATE_USERS {
            errors.push(FieldError::new(
                "/value/users",
                "too_many",
                format!("At most {MAX_GATE_USERS} users are allowed"),
            ));
        }
        if self.groups.len() > MAX_GATE_GROUPS {
            errors.push(FieldError::new(
                "/value/groups",
                "too_many",
                format!("At most {MAX_GATE_GROUPS} groups are allowed"),
            ));
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }

    fn normalize(&mut self) {
        self.users.sort_unstable();
        self.users.dedup();
        self.groups.sort_unstable();
        self.groups.dedup();
    }
}

/// The sticky bucket in `0..10_000` for a gate key and user.
///
/// Hashes `b"harness-gate\0" ‖ key ‖ b"\0" ‖ user.as_bytes()` with SHA-256,
/// reads the first eight bytes as a big-endian `u64`, and takes modulo 10,000.
#[must_use]
pub fn bucket(key: &str, user: Uuid) -> u16 {
    let mut hasher = Sha256::new();
    hasher.update(b"harness-gate\0");
    hasher.update(key.as_bytes());
    hasher.update(b"\0");
    hasher.update(user.as_bytes());
    let digest = hasher.finalize();
    let mut first = [0; 8];
    first.copy_from_slice(&digest[..8]);
    // The remainder is at most 9,999, so it always fits in u16.
    #[allow(clippy::cast_possible_truncation)]
    let bucket = (u64::from_be_bytes(first) % 10_000) as u16;
    bucket
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use crate::SettingValue;
    use serde_json::json;

    #[test]
    fn validation_reports_every_exceeded_limit() {
        let gate = Gate {
            all: false,
            percentage: 101,
            users: (0..1_001).map(Uuid::from_u128).collect(),
            groups: (0..101).map(Uuid::from_u128).collect(),
        };
        let errors = gate.check().expect_err("all three limits exceeded");
        let pointers: Vec<_> = errors.iter().map(|error| error.pointer.as_str()).collect();
        assert_eq!(
            pointers,
            ["/value/percentage", "/value/users", "/value/groups"]
        );
    }

    #[test]
    fn validation_accepts_the_limits() {
        assert_eq!(MAX_GATE_USERS, 1_000);
        assert_eq!(MAX_GATE_GROUPS, 100);
        let gate = Gate {
            percentage: 100,
            users: (0..1_000).map(Uuid::from_u128).collect(),
            groups: (0..100).map(Uuid::from_u128).collect(),
            ..Gate::off()
        };
        assert_eq!(gate.check(), Ok(()));
        assert_eq!(Gate::off().check(), Ok(()));
    }

    #[test]
    fn normalization_sorts_and_deduplicates_both_lists() {
        let one = Uuid::from_u128(1);
        let two = Uuid::from_u128(2);
        let mut gate = Gate {
            users: vec![two, one, two],
            groups: vec![two, two, one],
            ..Gate::off()
        };
        gate.normalize();
        assert_eq!(gate.users, [one, two]);
        assert_eq!(gate.groups, [one, two]);
        let once = gate.clone();
        gate.normalize();
        assert_eq!(gate, once);
    }

    #[test]
    fn empty_json_defaults_to_off() {
        assert_eq!(
            serde_json::from_value::<Gate>(json!({})).expect("defaulted gate"),
            Gate::off()
        );
        assert_eq!(
            Gate::on(),
            Gate {
                all: true,
                ..Gate::off()
            }
        );
    }

    #[test]
    fn pinned_bucket_vector() {
        // Independently computed once with hashlib.sha256 and big-endian int.from_bytes.
        let user = Uuid::parse_str("00000000-0000-7000-8000-000000000042").expect("fixed UUID");
        assert_eq!(bucket("tasks.enabled", user), 2_962);
    }
}
