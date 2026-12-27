//! D6 projection of every content-bearing metadata field. Diff rows are the handler's job.

use wrapt_core::principal::{DataClass, DataClassSet};
use wrapt_shell_api::Proposal;

/// Project a fresh read DTO. The diff must already be rendered for this reader by the handler;
/// codes and value-free policy outcomes remain visible regardless of field classes.
pub(crate) fn project(
    mut p: Proposal,
    effective: DataClassSet,
    field_classes: &[DataClass],
) -> Proposal {
    if field_classes
        .iter()
        .any(|class| !effective.contains(*class))
    {
        p.rationale_md = None;
        p.sources = None;
        p.confidence = None;
        if let Some(decision) = &mut p.decision {
            decision.note = None;
            decision.detail_code = None;
        }
        if let Some(transitions) = &mut p.transitions {
            for transition in transitions {
                transition.note = None;
            }
        }
        if let Some(error) = &mut p.error {
            error.message = None;
        }
        p.redacted = true;
    }
    p
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn proposal() -> Proposal {
        let user = "01920000-0000-7000-8000-000000000001";
        let actor = json!({"type":"user", "user_id":user});
        let at = "2026-10-24T10:00:00Z";
        serde_json::from_value(json!({
            "id":user, "key":"PC-1", "ref":"PC-1", "kind":"crm.field", "class":"entity_patch", "state":"rejected", "target_ref":"C-1", "base_version":1, "stale_at":null,
            "rationale_md":"private rationale", "sources":[{"label":"private source", "url":"https://acme.example/a"}], "confidence":0.9, "redacted":false,
            "source_ref":"user", "proposer":actor, "created_by":user, "reviewers":[user], "decided_by":"user",
            "decision":{"by":actor,"at":at,"reason_code":"wrong","detail_code":"private_detail","note":"private note","edited":true,"rebased_from":1},
            "policy_outcome":{"mode":"review","guards":[],"outcome":"proposed"},
            "applied":{"version":2,"created_ref":null,"at":at}, "error":{"code":"forbidden","message":"private error"}, "op":null,"test":false,"expires_at":at,"version":1,"created_at":at,"updated_at":at,
            "transitions":[{"seq":1,"from":"pending","to":"rejected","actor":actor,"at":at,"note":"private history"}]
        })).unwrap()
    }

    #[test]
    fn project_hides_every_content_field_but_preserves_codes() {
        let required = [DataClass::CrmPii, DataClass::Secrets];
        for classes in [
            DataClassSet::empty(),
            [DataClass::CrmPii].into_iter().collect(),
        ] {
            let before = proposal();
            let projected = project(before.clone(), classes, &required);
            assert!(projected.redacted);
            let mut expected = serde_json::to_value(before).unwrap();
            for pointer in [
                "/rationale_md",
                "/sources",
                "/confidence",
                "/decision/note",
                "/decision/detail_code",
                "/transitions/0/note",
                "/error/message",
            ] {
                *expected.pointer_mut(pointer).unwrap() = Value::Null;
            }
            expected["redacted"] = json!(true);
            let actual = serde_json::to_value(projected).unwrap();
            assert_eq!(actual, expected);
            assert_eq!(actual["decision"]["reason_code"], "wrong");
            assert_eq!(actual["error"]["code"], "forbidden");
            assert!(!actual.to_string().contains("private"));
        }
    }

    #[test]
    fn project_shows_every_content_field_with_all_classes_or_no_classification() {
        let p = proposal();
        assert_eq!(
            project(
                p.clone(),
                DataClassSet::ALL,
                &[DataClass::CrmPii, DataClass::Secrets]
            ),
            p
        );
        assert_eq!(project(p.clone(), DataClassSet::empty(), &[]), p);
        let mut empty = p;
        empty.decision = None;
        empty.error = None;
        empty.transitions = None;
        assert!(project(empty, DataClassSet::empty(), &[DataClass::CrmPii]).redacted);
    }
}
