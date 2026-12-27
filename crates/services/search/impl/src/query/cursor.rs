//! Keyset cursors (plan D11 "Paging"): `{"k": [tier, score, entity_id], "t0": ts, "h": hash}`,
//! base64url without padding.
//!
//! `h` binds a cursor to its query: the first 16 bytes (hex) of SHA-256 over the normalized
//! request without `limit` and `cursor`. `t0` is the first page's evaluation time, reused by
//! every later page so recency does not drift.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_search_api::{Group, SearchError, ValidatedRequest};

/// What a cursor says: the sort key of the last item returned, and which query it belongs to.
#[derive(Debug, Clone, PartialEq)]
pub struct Cursor {
    /// `0` for the pinned exact-reference entity, `1` for everything else.
    pub tier: u8,
    /// The score of the last item.
    pub score: f64,
    /// The entity id of the last item.
    pub entity_id: Uuid,
    /// The evaluation time of the first page.
    pub t0: Timestamp,
    /// The request hash.
    pub hash: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Wire {
    k: (u8, f64, Uuid),
    t0: Timestamp,
    h: String,
}

impl Cursor {
    /// The wire form.
    #[must_use]
    pub fn encode(&self) -> String {
        let wire = Wire {
            k: (self.tier, self.score, self.entity_id),
            t0: self.t0,
            h: self.hash.clone(),
        };
        // Plain numbers, strings and timestamps always serialize.
        let json = serde_json::to_vec(&wire).unwrap_or_default();
        URL_SAFE_NO_PAD.encode(json)
    }

    /// Reads a cursor.
    ///
    /// # Errors
    /// [`SearchError::InvalidQuery`] at `/cursor` when the text is not a cursor of this version.
    pub fn decode(text: &str) -> Result<Self, SearchError> {
        let bad = || SearchError::invalid("/cursor", "not a valid cursor");
        let bytes = URL_SAFE_NO_PAD.decode(text).map_err(|_| bad())?;
        let wire: Wire = serde_json::from_slice(&bytes).map_err(|_| bad())?;
        let (tier, score, entity_id) = wire.k;
        if tier > 1 || !score.is_finite() {
            return Err(bad());
        }
        Ok(Self {
            tier,
            score,
            entity_id,
            t0: wire.t0,
            hash: wire.h,
        })
    }

    /// Checks that the cursor was issued for `expected` (a [`request_hash`]).
    ///
    /// # Errors
    /// [`SearchError::CursorMismatch`] for another query.
    pub fn check(&self, expected: &str) -> Result<(), SearchError> {
        if self.hash == expected {
            Ok(())
        } else {
            Err(SearchError::CursorMismatch)
        }
    }
}

/// The hash of a request, without `limit` and `cursor`. `kind` is `Some` for a group's own
/// cursor in `group=kind`: the hash of the equivalent `group=none` request with
/// `kinds = [kind]`, so the continuation is an ordinary `group=none` request.
#[must_use]
pub fn request_hash(req: &ValidatedRequest, kind: Option<&str>) -> String {
    let (kinds, group) = match kind {
        Some(kind) => (Some(vec![kind.to_owned()]), Group::None),
        None => {
            let mut kinds = req.kinds.clone();
            if let Some(kinds) = &mut kinds {
                kinds.sort_unstable();
                kinds.dedup();
            }
            (kinds, req.group)
        }
    };
    let mut facets: Vec<String> = req
        .facets
        .iter()
        .map(|c| serde_json::to_string(c).unwrap_or_default())
        .collect();
    facets.sort_unstable();
    let mut normalized = serde_json::json!({
        "q": req.q,
        "kinds": kinds,
        "facets": facets,
        "group": match group { Group::Kind => "kind", Group::None => "none" },
    });
    // Only a named project joins the hash, so a request without one hashes as it always did.
    if let (Some(project), Some(map)) = (&req.project, normalized.as_object_mut()) {
        map.insert("project".to_owned(), serde_json::json!(project));
    }
    let digest = Sha256::digest(normalized.to_string().as_bytes());
    digest[..16]
        .iter()
        .fold(String::with_capacity(32), |mut out, b| {
            use std::fmt::Write;
            let _ = write!(out, "{b:02x}");
            out
        })
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use wrapt_search_api::{FacetCondition, FacetOp};

    use super::*;

    fn req() -> ValidatedRequest {
        ValidatedRequest {
            q: "nort".into(),
            kinds: Some(vec!["note".into(), "meeting".into()]),
            facets: vec![],
            group: Group::None,
            limit: 20,
            cursor: None,
            project: None,
        }
    }

    #[test]
    fn a_named_project_changes_the_hash_and_none_leaves_it() {
        let base = req();
        let halcyon = ValidatedRequest {
            project: Some("halcyon".into()),
            ..req()
        };
        let other = ValidatedRequest {
            project: Some("meridian".into()),
            ..req()
        };
        assert_ne!(request_hash(&base, None), request_hash(&halcyon, None));
        assert_ne!(request_hash(&halcyon, None), request_hash(&other, None));
        // the hash of a request without a project is the one issued before the parameter existed
        let legacy = json!({
            "q": "nort", "kinds": ["meeting", "note"], "facets": Vec::<String>::new(), "group": "none",
        });
        let digest = Sha256::digest(legacy.to_string().as_bytes());
        let hex: String = digest[..16].iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(request_hash(&base, None), hex);
    }

    fn cursor() -> Cursor {
        Cursor {
            tier: 1,
            score: 7.123_456_789_012_345,
            entity_id: Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0042),
            t0: "2026-10-24T09:30:00.123456Z".parse().unwrap(),
            hash: request_hash(&req(), None),
        }
    }

    #[test]
    fn a_cursor_round_trips_exactly() {
        let c = cursor();
        assert_eq!(Cursor::decode(&c.encode()).unwrap(), c);
    }

    #[test]
    fn every_finite_score_round_trips_bit_for_bit() {
        for score in [
            0.0,
            f64::MIN_POSITIVE,
            1.0 / 3.0,
            0.1 + 0.2,
            12.4,
            1e300,
            f64::MAX,
            2.0 * f64::from(0.923_077_f32) * 3.0,
        ] {
            let c = Cursor { score, ..cursor() };
            let back = Cursor::decode(&c.encode()).unwrap();
            assert_eq!(back.score.to_bits(), score.to_bits(), "{score}");
        }
    }

    #[test]
    fn the_wire_form_is_url_safe_json() {
        let text = cursor().encode();
        assert!(!text.contains(['+', '/', '=']), "{text}");
        let json: serde_json::Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(&text).unwrap()).unwrap();
        assert_eq!(json["k"][0], 1);
        assert!(json["k"][2].is_string() && json["t0"].is_string() && json["h"].is_string());
    }

    #[test]
    fn garbage_and_unknown_members_are_invalid_at_cursor() {
        let enc = |v: serde_json::Value| URL_SAFE_NO_PAD.encode(v.to_string());
        let id = Uuid::from_u128(1).to_string();
        for bad in [
            "%%%".to_owned(),
            "e30".to_owned(),
            URL_SAFE_NO_PAD.encode("not json"),
            enc(json!({"k": [1, 2.0, id], "t0": "2026-10-24T09:30:00Z", "h": "x", "extra": 1})),
            enc(json!({"k": [1, 2.0], "t0": "2026-10-24T09:30:00Z", "h": "x"})),
            enc(json!({"k": [2, 2.0, id], "t0": "2026-10-24T09:30:00Z", "h": "x"})),
            enc(json!({"k": [1, 2.0, id], "t0": "yesterday", "h": "x"})),
        ] {
            match Cursor::decode(&bad) {
                Err(SearchError::InvalidQuery { pointer, .. }) => assert_eq!(pointer, "/cursor"),
                other => panic!("{bad}: {other:?}"),
            }
        }
    }

    #[test]
    fn the_hash_ignores_limit_cursor_and_kind_order() {
        let a = request_hash(&req(), None);
        let mut b = req();
        b.limit = 3;
        b.cursor = Some("zzz".into());
        b.kinds = Some(vec!["meeting".into(), "note".into(), "meeting".into()]);
        assert_eq!(request_hash(&b, None), a);
        assert_eq!(a.len(), 32);
    }

    #[test]
    fn the_hash_changes_with_query_kinds_facets_and_group() {
        let base = request_hash(&req(), None);
        let mut q = req();
        q.q = "nor".into();
        let mut k = req();
        k.kinds = None;
        let mut f = req();
        f.facets = vec![FacetCondition {
            field: "status".into(),
            op: FacetOp::Eq,
            value: json!("open"),
        }];
        let mut g = req();
        g.group = Group::Kind;
        for other in [q, k, f, g] {
            assert_ne!(request_hash(&other, None), base);
        }
    }

    #[test]
    fn a_group_cursor_hashes_like_the_equivalent_group_none_request() {
        let mut grouped = req();
        grouped.group = Group::Kind;
        grouped.limit = 5;
        let mut flat = req();
        flat.kinds = Some(vec!["note".into()]);
        flat.group = Group::None;
        assert_eq!(
            request_hash(&grouped, Some("note")),
            request_hash(&flat, None)
        );
        assert_ne!(
            request_hash(&grouped, Some("meeting")),
            request_hash(&flat, None)
        );
    }

    #[test]
    fn a_cursor_of_another_query_is_a_mismatch() {
        let c = cursor();
        assert_eq!(c.check(&request_hash(&req(), None)), Ok(()));
        assert_eq!(c.check("0123"), Err(SearchError::CursorMismatch));
    }
}
