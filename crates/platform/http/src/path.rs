//! Item paths (ADR-0004 D14): `/widgets/{key-or-id}` accepts a canonical human key (`WG-12`) or a
//! UUID.

use std::str::FromStr;

use uuid::Uuid;
use wrapt_core::error::ErrorCode;
use wrapt_core::refs::HumanKey;

use crate::ApiError;

/// The identifier in an item path: a canonical human key or a UUID.
///
/// Parsing is strict: a key must be written exactly as it prints (`WG-12`, upper-case prefix, no
/// leading zeros, no child or anchor), and a UUID in its hyphenated form (any case). Anything else
/// is `404 not_found`, so probing an item path never says more than "not found".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyOrId {
    /// A human key such as `WG-12`.
    Key(HumanKey),
    /// An entity id.
    Id(Uuid),
}

impl FromStr for KeyOrId {
    type Err = ApiError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let not_found = || ApiError::from_code(ErrorCode::NotFound);
        if s.len() == 36 {
            return Uuid::parse_str(s).map(Self::Id).map_err(|_| not_found());
        }
        match HumanKey::from_str(s) {
            Ok(key) if key.to_string() == s => Ok(Self::Key(key)),
            _ => Err(not_found()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case("WG-12")]
    #[case("T-1")]
    #[case("PC-999999999999")]
    fn canonical_keys_parse(#[case] s: &str) {
        let KeyOrId::Key(k) = s.parse::<KeyOrId>().unwrap() else {
            panic!("not a key");
        };
        assert_eq!(k.to_string(), s);
    }

    #[rstest]
    #[case("0192a3b4-c5d6-7e8f-9a0b-1c2d3e4f5a6b")]
    #[case("0192A3B4-C5D6-7E8F-9A0B-1C2D3E4F5A6B")]
    fn uuids_parse(#[case] s: &str) {
        assert!(matches!(s.parse::<KeyOrId>().unwrap(), KeyOrId::Id(_)));
    }

    #[rstest]
    #[case("")]
    #[case("wg-12")]
    #[case("WG-012")]
    #[case("WG-0")]
    #[case("WG-")]
    #[case("-12")]
    #[case("WG12")]
    #[case("WG-12/part-1")]
    #[case("WG-12@01:40")]
    #[case("WG-12 ")]
    #[case("gx:acct")]
    #[case("0192a3b4c5d67e8f9a0b1c2d3e4f5a6b")]
    #[case("{0192a3b4-c5d6-7e8f-9a0b-1c2d3e4f5a6b}")]
    #[case("0192a3b4-c5d6-7e8f-9a0b-1c2d3e4f5a6z")]
    #[case("WG-12; DROP TABLE x")]
    #[case("../etc/passwd")]
    fn everything_else_is_not_found(#[case] s: &str) {
        let err = s.parse::<KeyOrId>().unwrap_err();
        assert_eq!(err.status(), 404, "{s:?}");
        assert_eq!(err.problem().code, ErrorCode::NotFound);
    }
}
