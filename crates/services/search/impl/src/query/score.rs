//! Scoring, ordering and collapsing (plan D11).
//!
//! A document's score depends only on its own inputs and the evaluation time `t0`, never on
//! other results, so an entity's score changes only when its own documents change and a keyset
//! cursor stays stable:
//!
//! `base = 2.0*exact + 1.0*fulltext + 0.6*trigram`, times: x3 for an exact reference or an exact
//! title (case- and accent-insensitive), recency `1 + 0.5^(age_days / 90)`, x1.5 when the viewer
//! is in `affinity`, x1.5 for `decision` and x1.3 for `topic` parts, x0.5 for `status =
//! "suggested"`.

use std::cmp::Ordering;
use std::collections::HashSet;

use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_search_api::{Anchor, Part};

/// Recency half-life, in days.
const HALF_LIFE_DAYS: f64 = 90.0;
const MICROS_PER_DAY: f64 = 86_400_000_000.0;
/// Most `more_anchors` of a hit.
pub(crate) const MORE_ANCHORS_MAX: usize = 2;

/// One matching document's inputs, as the scoring statement reads them.
#[derive(Debug, Clone)]
pub(crate) struct DocInputs {
    pub doc_id: Uuid,
    pub entity_id: Uuid,
    pub reference: String,
    pub kind: String,
    pub part: Part,
    pub anchor: Option<Anchor>,
    /// The `exact` retriever matched (the canonical reference or a keyword).
    pub exact: bool,
    /// The title equals the query, ignoring case and accents.
    pub title_exact: bool,
    pub fulltext: f64,
    pub trigram: f64,
    /// The viewer is in the document's `affinity`.
    pub affinity: bool,
    /// Another document of the entity says the same and more.
    pub plain: bool,
    /// The `status` facet is the string `suggested`.
    pub suggested: bool,
    /// `occurred_at`, else `updated_at`.
    pub at: Timestamp,
}

/// The score of one document at evaluation time `t0`.
pub(crate) fn doc_score(d: &DocInputs, t0: Timestamp) -> f64 {
    let base = 2.0 * f64::from(u8::from(d.exact)) + d.fulltext + 0.6 * d.trigram;
    let age_us = (t0.as_microsecond() - d.at.as_microsecond()).max(0);
    // Microsecond counts below 2^53 are exact in an f64.
    #[allow(clippy::cast_precision_loss)]
    let age_days = age_us as f64 / MICROS_PER_DAY;
    let mut score = base * (1.0 + 0.5_f64.powf(age_days / HALF_LIFE_DAYS));
    if d.exact || d.title_exact {
        score *= 3.0;
    }
    if d.affinity {
        score *= 1.5;
    }
    score *= match d.part {
        Part::Decision => 1.5,
        Part::Topic => 1.3,
        _ => 1.0,
    };
    if d.suggested {
        score *= 0.5;
    }
    score
}

/// One entity of the results: its best document and its place in the order.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct EntityHit {
    pub entity_id: Uuid,
    pub reference: String,
    pub kind: String,
    /// `0` for the pinned exact-reference entity, else `1`.
    pub tier: u8,
    pub score: f64,
    pub best_doc: Uuid,
    pub anchor: Option<Anchor>,
    pub more_anchors: Vec<String>,
}

/// The order of the results: tier, then score (best first), then entity id.
pub(crate) fn order(a: &EntityHit, b: &EntityHit) -> Ordering {
    (a.tier, b.score.total_cmp(&a.score), a.entity_id).cmp(&(b.tier, Ordering::Equal, b.entity_id))
}

/// Whether `hit` sorts strictly after the cursor key `(tier, score, entity_id)`.
pub(crate) fn is_after(hit: &EntityHit, tier: u8, score: f64, entity_id: Uuid) -> bool {
    (hit.tier, score.total_cmp(&hit.score), hit.entity_id) > (tier, Ordering::Equal, entity_id)
}

fn part_rank(part: Part) -> u8 {
    match part {
        Part::Main => 0,
        Part::Decision => 1,
        Part::Topic => 2,
        Part::Segment => 3,
        Part::Block => 4,
        Part::Message => 5,
    }
}

/// Collapses documents to one hit per entity (the best document; a plain one only where no other
/// was found), orders them, and pins the entity whose reference is `canonical` first.
pub(crate) fn collapse(
    docs: Vec<DocInputs>,
    t0: Timestamp,
    canonical: Option<&str>,
) -> Vec<EntityHit> {
    let ordinary: HashSet<Uuid> = docs
        .iter()
        .filter(|d| !d.plain)
        .map(|d| d.entity_id)
        .collect();
    let mut scored: Vec<(f64, DocInputs)> = docs
        .into_iter()
        .filter(|d| !d.plain || !ordinary.contains(&d.entity_id))
        .map(|d| (doc_score(&d, t0), d))
        .collect();
    // Best document first within an entity: score, then part, then id (deterministic).
    scored.sort_by(|(sa, a), (sb, b)| {
        (a.entity_id, sb.total_cmp(sa), part_rank(a.part), a.doc_id).cmp(&(
            b.entity_id,
            Ordering::Equal,
            part_rank(b.part),
            b.doc_id,
        ))
    });
    let mut hits: Vec<EntityHit> = Vec::new();
    let mut current: Option<Uuid> = None;
    for (score, d) in scored {
        if current == Some(d.entity_id)
            && let Some(hit) = hits.last_mut()
        {
            if hit.more_anchors.len() < MORE_ANCHORS_MAX
                && let Some(anchor) = &d.anchor
            {
                let text = format!("{}{}", hit.reference, anchor.suffix());
                let best = hit
                    .anchor
                    .as_ref()
                    .map(|a| format!("{}{}", hit.reference, a.suffix()));
                if best.as_deref() != Some(text.as_str()) && !hit.more_anchors.contains(&text) {
                    hit.more_anchors.push(text);
                }
            }
            continue;
        }
        current = Some(d.entity_id);
        hits.push(EntityHit {
            entity_id: d.entity_id,
            tier: u8::from(canonical != Some(d.reference.as_str())),
            reference: d.reference,
            kind: d.kind,
            score,
            best_doc: d.doc_id,
            anchor: d.anchor,
            more_anchors: Vec::new(),
        });
    }
    hits.sort_by(order);
    hits
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    fn t0() -> Timestamp {
        t("2026-10-24T00:00:00Z")
    }

    fn doc(n: u128) -> DocInputs {
        DocInputs {
            doc_id: Uuid::from_u128(n * 100),
            entity_id: Uuid::from_u128(n),
            reference: format!("WG-{n}"),
            kind: "widget".into(),
            part: Part::Main,
            anchor: None,
            exact: false,
            title_exact: false,
            fulltext: 0.0,
            trigram: 0.0,
            affinity: false,
            plain: false,
            suggested: false,
            at: t0(),
        }
    }

    /// A plain document never changes the place of an entity that was found without it, and is
    /// the result where it is all that was found.
    #[test]
    fn a_plain_document_gives_way_to_the_others_of_its_entity() {
        let ordinary = DocInputs {
            trigram: 0.2,
            ..doc(1)
        };
        let plain = |n: u128| DocInputs {
            doc_id: Uuid::from_u128(n * 100 + 1),
            exact: true,
            plain: true,
            ..doc(n)
        };
        let alone = collapse(vec![ordinary.clone()], t0(), None);
        assert_eq!(collapse(vec![plain(1), ordinary], t0(), None), alone);
        let hits = collapse(vec![plain(2)], t0(), None);
        assert_eq!(hits[0].best_doc, Uuid::from_u128(201));
    }

    fn close(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-12, "{a} != {b}");
    }

    #[test]
    fn the_base_weights_exact_fulltext_and_trigram() {
        // age 0: recency x2
        close(
            doc_score(
                &DocInputs {
                    exact: true,
                    ..doc(1)
                },
                t0(),
            ),
            2.0 * 2.0 * 3.0,
        );
        close(
            doc_score(
                &DocInputs {
                    fulltext: 0.5,
                    ..doc(1)
                },
                t0(),
            ),
            0.5 * 2.0,
        );
        close(
            doc_score(
                &DocInputs {
                    trigram: 0.5,
                    ..doc(1)
                },
                t0(),
            ),
            0.6 * 0.5 * 2.0,
        );
        close(
            doc_score(
                &DocInputs {
                    fulltext: 0.25,
                    trigram: 0.5,
                    ..doc(1)
                },
                t0(),
            ),
            (0.25 + 0.3) * 2.0,
        );
    }

    #[test]
    fn an_exact_title_triples_without_adding_to_the_base() {
        let plain = DocInputs {
            fulltext: 0.4,
            ..doc(1)
        };
        let titled = DocInputs {
            title_exact: true,
            ..plain.clone()
        };
        close(doc_score(&titled, t0()), 3.0 * doc_score(&plain, t0()));
    }

    #[test]
    fn recency_halves_every_ninety_days() {
        let at = |s: &str| DocInputs {
            fulltext: 1.0,
            at: t(s),
            ..doc(1)
        };
        close(doc_score(&at("2026-10-24T00:00:00Z"), t0()), 2.0);
        close(doc_score(&at("2026-07-26T00:00:00Z"), t0()), 1.5); // 90 days
        close(doc_score(&at("2026-04-27T00:00:00Z"), t0()), 1.0 + 0.25); // 180 days
        // the future counts as now: never above x2
        close(doc_score(&at("2027-10-24T00:00:00Z"), t0()), 2.0);
        // very old tends to x1
        assert!(doc_score(&at("2000-01-01T00:00:00Z"), t0()) < 1.0001);
    }

    #[test]
    fn boosts_multiply() {
        let base = DocInputs {
            fulltext: 1.0,
            ..doc(1)
        };
        let b = doc_score(&base, t0());
        close(
            doc_score(
                &DocInputs {
                    affinity: true,
                    ..base.clone()
                },
                t0(),
            ),
            b * 1.5,
        );
        close(
            doc_score(
                &DocInputs {
                    part: Part::Decision,
                    ..base.clone()
                },
                t0(),
            ),
            b * 1.5,
        );
        close(
            doc_score(
                &DocInputs {
                    part: Part::Topic,
                    ..base.clone()
                },
                t0(),
            ),
            b * 1.3,
        );
        close(
            doc_score(
                &DocInputs {
                    part: Part::Segment,
                    ..base.clone()
                },
                t0(),
            ),
            b,
        );
        close(
            doc_score(
                &DocInputs {
                    suggested: true,
                    ..base.clone()
                },
                t0(),
            ),
            b * 0.5,
        );
        close(
            doc_score(
                &DocInputs {
                    affinity: true,
                    suggested: true,
                    part: Part::Topic,
                    ..base
                },
                t0(),
            ),
            b * 1.5 * 0.5 * 1.3,
        );
    }

    #[test]
    fn the_same_inputs_give_the_same_bits() {
        let d = DocInputs {
            fulltext: 0.123_456_7,
            trigram: 0.456_789,
            ..doc(1)
        };
        assert_eq!(
            doc_score(&d, t0()).to_bits(),
            doc_score(&d.clone(), t0()).to_bits()
        );
    }

    #[test]
    fn collapse_keeps_the_best_document_per_entity() {
        let mut low = DocInputs {
            fulltext: 0.2,
            part: Part::Segment,
            ..doc(1)
        };
        low.doc_id = Uuid::from_u128(11);
        let mut high = DocInputs {
            fulltext: 0.9,
            part: Part::Segment,
            ..doc(1)
        };
        high.doc_id = Uuid::from_u128(12);
        let hits = collapse(vec![low, high, doc_with_score(2, 0.1)], t0(), None);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].entity_id, Uuid::from_u128(1));
        assert_eq!(hits[0].best_doc, Uuid::from_u128(12));
        close(hits[0].score, 0.9 * 2.0);
    }

    fn doc_with_score(n: u128, fulltext: f64) -> DocInputs {
        DocInputs { fulltext, ..doc(n) }
    }

    fn seg(n: u128, ms: u64, fulltext: f64) -> DocInputs {
        DocInputs {
            doc_id: Uuid::from_u128(1000 + n),
            part: Part::Segment,
            anchor: Some(Anchor::Segment {
                t_ms: ms,
                end_ms: ms + 1,
                speaker: None,
            }),
            fulltext,
            ..doc(1)
        }
    }

    #[test]
    fn more_anchors_come_from_other_documents_best_first_at_most_two() {
        let hits = collapse(
            vec![
                seg(1, 130_000, 0.9),
                seg(2, 195_000, 0.5),
                seg(3, 60_000, 0.4),
                seg(4, 1_000, 0.1),
            ],
            t0(),
            None,
        );
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].anchor.as_ref().unwrap().suffix(), "@00:02:10");
        assert_eq!(hits[0].more_anchors, vec!["WG-1@00:03:15", "WG-1@00:01:00"]);
    }

    #[test]
    fn more_anchors_skip_the_primary_anchor_and_repeats() {
        let hits = collapse(
            vec![
                seg(1, 130_000, 0.9),
                seg(2, 130_400, 0.8),
                seg(3, 130_900, 0.7),
            ],
            t0(),
            None,
        );
        // all three render as @00:02:10
        assert!(hits[0].more_anchors.is_empty());
    }

    #[test]
    fn the_canonical_reference_is_pinned_first_whatever_the_others_score() {
        let strong = DocInputs {
            exact: true,
            fulltext: 1.0,
            trigram: 1.0,
            ..doc(9)
        };
        let pinned = DocInputs {
            exact: true,
            ..doc(5)
        };
        let hits = collapse(
            vec![strong, pinned, doc_with_score(1, 0.1)],
            t0(),
            Some("WG-5"),
        );
        let refs: Vec<_> = hits
            .iter()
            .map(|h| (h.reference.as_str(), h.tier))
            .collect();
        assert_eq!(refs, [("WG-5", 0), ("WG-9", 1), ("WG-1", 1)]);
    }

    #[test]
    fn equal_scores_are_ordered_by_entity_id() {
        let docs = (1..=5).rev().map(|n| doc_with_score(n, 0.5)).collect();
        let hits = collapse(docs, t0(), None);
        let ids: Vec<u128> = hits.iter().map(|h| h.entity_id.as_u128()).collect();
        assert_eq!(ids, [1, 2, 3, 4, 5]);
    }

    #[test]
    fn is_after_follows_the_sort_order() {
        let docs = vec![
            DocInputs {
                exact: true,
                ..doc(7)
            },
            doc_with_score(1, 0.9),
            doc_with_score(2, 0.9),
            doc_with_score(3, 0.5),
        ];
        let hits = collapse(docs, t0(), Some("WG-7"));
        // each hit is after exactly the hits sorted before it
        for (i, key) in hits.iter().enumerate() {
            for (j, other) in hits.iter().enumerate() {
                assert_eq!(
                    is_after(other, key.tier, key.score, key.entity_id),
                    j > i,
                    "{i} {j}"
                );
            }
        }
    }
}
