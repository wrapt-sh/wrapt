//! The merges of contacts, without what the contacts are.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
use wrapt_core::ErrorCode;
use wrapt_core::principal::ProjectSet;
use wrapt_directory_api::{EntityKind, MergeMirror, UnmergeMirror};

use super::{Refused, json};

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Answer<T> {
    Ok(T),
    Error(Value),
}

/// Takes the values of the two contacts out of each merge in the answer. Of a merge in a project
/// that the caller does not reach only its id and its time stay, for whoever reads on from there:
/// without the row they would stop at it for ever.
pub(super) fn without_contacts(
    method: &str,
    answer: Vec<u8>,
    projects: &ProjectSet,
) -> Result<Vec<u8>, Refused> {
    let hidden = |project| !projects.contains(project);
    match method {
        "merges_since" => each(&answer, |m: MergeMirror| {
            let m = MergeMirror {
                snapshot: Value::Null,
                moved: Value::Null,
                choices: Value::Null,
                ..m
            };
            if !hidden(m.project_id) {
                return m;
            }
            MergeMirror {
                project_id: Uuid::nil(),
                entity: EntityKind::Person,
                from_id: Uuid::nil(),
                from_ref: None,
                into_id: Uuid::nil(),
                into_ref: None,
                actor: Uuid::nil(),
                undo_until: None,
                undone_at: None,
                ..m
            }
        }),
        "unmerges_since" => each(&answer, |u: UnmergeMirror| {
            if !hidden(u.project_id) {
                return u;
            }
            UnmergeMirror {
                merge_record: u.merge_record,
                project_id: Uuid::nil(),
                kind: EntityKind::Person,
                from_id: Uuid::nil(),
                from_ref: String::new(),
                into_id: Uuid::nil(),
                into_ref: String::new(),
                undone_at: u.undone_at,
            }
        }),
        // When a merge was undone, for whoever knows its id.
        "merge_undone" => Ok(answer),
        _ => Err(Refused::new(
            ErrorCode::Internal,
            format!("Nobody has decided what directory/{method} may say."),
        )),
    }
}

fn each<T: Serialize + DeserializeOwned>(
    answer: &[u8],
    show: impl Fn(T) -> T,
) -> Result<Vec<u8>, Refused> {
    let answer: Answer<Vec<T>> = serde_json::from_slice(answer)
        .map_err(|e| Refused::new(ErrorCode::Internal, e.to_string()))?;
    json(&match answer {
        Answer::Ok(rows) => Answer::Ok(rows.into_iter().map(show).collect()),
        error @ Answer::Error(_) => error,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// What the caller, who reaches the project `here`, gets of a row there and of one elsewhere.
    fn shown(method: &str, row: impl Fn(Uuid) -> Value) -> (Value, String) {
        let (here, there) = (Uuid::now_v7(), Uuid::now_v7());
        let sent = json!({"ok": [row(here), row(there)]});
        let only = ProjectSet::list([here]);
        let got = without_contacts(method, sent.to_string().into_bytes(), &only).unwrap();
        let got: Value = serde_json::from_slice(&got).unwrap();
        assert_eq!(got["ok"][0]["from_id"], sent["ok"][0]["from_id"]);
        assert_eq!(got["ok"][0]["into_ref"], "P-2");
        for (i, row) in got["ok"].as_array().unwrap().iter().enumerate() {
            for mark in ["id", "at", "merge_record", "undone_at"] {
                if mark != "undone_at" || method == "unmerges_since" {
                    assert_eq!(row[mark], sent["ok"][i][mark], "{mark}");
                }
            }
        }
        let hidden = got["ok"][1].to_string();
        for (name, value) in sent["ok"][1].as_object().unwrap() {
            let mark = ["id", "at", "merge_record", "undone_at"].contains(&name.as_str());
            assert!(
                mark || !hidden.contains(&value.to_string()),
                "{name}: {hidden}"
            );
        }
        (got["ok"][0].clone(), hidden)
    }

    #[test]
    fn a_merge_says_who_only_in_the_projects_of_the_caller() {
        let (here, _) = shown("merges_since", |project| {
            json!({"id": Uuid::now_v7(), "project_id": project, "entity": "organization",
                   "from_id": Uuid::now_v7(), "into_id": Uuid::now_v7(), "from_ref": "P-1",
                   "into_ref": "P-2", "actor": Uuid::now_v7(), "at": "2027-01-04T09:00:00Z",
                   "undo_until": "2027-02-04T09:00:00Z", "snapshot": {"name": "Ada"},
                   "moved": {"tasks": 1}, "choices": {"name": "from"}})
        });
        for values in ["snapshot", "moved", "choices"] {
            assert!(here[values].is_null(), "{values}");
        }
        shown("unmerges_since", |project| {
            json!({"merge_record": Uuid::now_v7(), "project_id": project, "kind": "organization",
                   "from_id": Uuid::now_v7(), "into_id": Uuid::now_v7(), "from_ref": "P-1",
                   "into_ref": "P-2", "undone_at": "2027-01-04T09:00:00Z"})
        });
    }

    #[test]
    fn an_error_stays_as_it_is_and_an_unknown_method_says_nothing() {
        let error = json!({"error": "forbidden"}).to_string().into_bytes();
        let got = without_contacts("merges_since", error.clone(), &ProjectSet::All).unwrap();
        assert_eq!(got, error);
        for (_, _, methods) in super::super::offered::BUILT_IN {
            for method in *methods {
                let same = without_contacts(method, error.clone(), &ProjectSet::All);
                assert_eq!(same.unwrap(), error, "{method}");
            }
        }
        assert!(without_contacts("people", error, &ProjectSet::All).is_err());
    }
}
