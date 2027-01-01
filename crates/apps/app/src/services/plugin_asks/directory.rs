//! The merges of contacts, without what the contacts are.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::ErrorCode;
use wrapt_core::principal::ProjectSet;

use super::{Refused, json};

/// Takes the two merged contacts out of each merge in the answer, and everything that says which
/// they are when the caller does not reach their project. Such a merge stays in the list: whoever
/// reads on from the last one would otherwise stop there for ever.
pub(super) fn without_contacts(answer: &[u8], projects: &ProjectSet) -> Result<Vec<u8>, Refused> {
    let mut answer: Value = serde_json::from_slice(answer)
        .map_err(|e| Refused::new(ErrorCode::Internal, e.to_string()))?;
    let Some(Value::Array(merges)) = answer.get_mut("ok") else {
        return json(&answer);
    };
    for merge in merges {
        let Some(merge) = merge.as_object_mut().filter(|m| m.contains_key("snapshot")) else {
            continue;
        };
        for values in ["snapshot", "moved", "choices"] {
            merge.insert(values.to_owned(), Value::Null);
        }
        let project = merge.get("project_id").and_then(Value::as_str);
        let project = project.and_then(|p| p.parse::<Uuid>().ok());
        if !project.is_some_and(|p| projects.contains(p)) {
            for id in ["project_id", "from_id", "into_id", "actor"] {
                merge.insert(id.to_owned(), json!(Uuid::nil()));
            }
            merge.insert("from_ref".to_owned(), Value::Null);
            merge.insert("into_ref".to_owned(), Value::Null);
        }
    }
    json(&answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_merge_says_who_only_in_the_projects_of_the_caller() {
        let (here, there) = (Uuid::now_v7(), Uuid::now_v7());
        let merge = |project: Uuid| {
            json!({"id": Uuid::now_v7(), "project_id": project, "from_id": Uuid::now_v7(),
                   "into_id": Uuid::now_v7(), "from_ref": "P-1", "into_ref": "P-2",
                   "actor": Uuid::now_v7(), "at": "2027-01-04T09:00:00Z",
                   "snapshot": {"name": "Ada"}, "moved": {"tasks": 1}, "choices": {"name": "from"}})
        };
        let sent = json!({"ok": [merge(here), merge(there)]});
        let got = without_contacts(sent.to_string().as_bytes(), &ProjectSet::list([here])).unwrap();
        let got: Value = serde_json::from_slice(&got).unwrap();
        for (i, merge) in got["ok"].as_array().unwrap().iter().enumerate() {
            assert_eq!(merge["id"], sent["ok"][i]["id"]);
            assert_eq!(merge["at"], sent["ok"][i]["at"]);
            for values in ["snapshot", "moved", "choices"] {
                assert!(merge[values].is_null(), "{values}");
            }
        }
        assert_eq!(got["ok"][0]["from_id"], sent["ok"][0]["from_id"]);
        assert_eq!(got["ok"][0]["into_ref"], "P-2");
        let hidden = got["ok"][1].to_string();
        for value in ["project_id", "from_id", "into_id", "actor"] {
            assert!(
                !hidden.contains(sent["ok"][1][value].as_str().unwrap()),
                "{value}"
            );
        }
        assert!(!hidden.contains("P-1"));
    }

    #[test]
    fn everything_else_stays_as_it_is() {
        for answer in [
            json!({"ok": null}),
            json!({"error": "forbidden"}),
            json!({"ok": [{"kind": "person"}]}),
        ] {
            let got = without_contacts(answer.to_string().as_bytes(), &ProjectSet::All).unwrap();
            assert_eq!(serde_json::from_slice::<Value>(&got).unwrap(), answer);
        }
    }
}
