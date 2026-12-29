//! The event envelope of ADR-0006 and the ACL snapshot rule (plan D5, D13).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;
use wrapt_core::actor::Actor;
use wrapt_core::id::CorrelationId;
use wrapt_core::principal::{DataClass, DataClassSet, Opener};
use wrapt_core::refs::Ref;
use wrapt_core::{Timestamp, Version, id};

id!(
    /// The id of an event (UUIDv7, ADR-0003).
    pub EventId
);
id!(
    /// The id of an `audit.entry` or `audit.agent_call` row.
    pub AuditId
);
id!(
    /// The id of an `events.activity` row.
    pub ActivityEntryId
);

/// What an event is about: the entity's reference, id and version after the change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subject {
    /// The entity's reference (`T-205`).
    #[serde(rename = "ref")]
    pub reference: Ref,
    /// The entity's id.
    pub id: Uuid,
    /// The entity's version after the change; consumers ignore events older than what they hold.
    pub version: Option<Version>,
}

/// Who may see the subject (ADR-0009).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Visibility {
    /// Everyone in the organisation except guests.
    Org,
    /// Only the listed principals.
    Restricted,
}

/// A snapshot of the subject's visibility, so fan-out filtering needs no lookup per event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AclSnapshot {
    /// `org` or `restricted`.
    pub visibility: Visibility,
    /// Users, groups and membership sets that may read the subject.
    pub principals: Vec<Uuid>,
    /// The entity-level data class, if any: the primary class, the first of the subject's classes.
    pub data_class: Option<String>,
    /// Every class of a subject that carries two or more (wire names, in the canonical
    /// [`DataClass::ALL`] order, `data_class` first); empty otherwise, and then omitted from the
    /// JSON so a single-class snapshot is byte-identical to the one ADR-0006 shows. A reader needs
    /// every class in `data_class` and `data_classes` together ([`Self::required_classes`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub data_classes: Vec<String>,
    /// The subject's project (ADR-0112), when it has one. Omitted from the JSON when absent, so a
    /// snapshot of an entity without a project (and every snapshot while isolation is off and no
    /// module supplies one) is byte-identical to the one ADR-0006 shows. For the snapshot of an
    /// event about two entities ([`Self::conjunction`]) this is the smallest id of every project
    /// involved and [`also_projects`](Self::also_projects) holds the rest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<Uuid>,
    /// The other projects of a conjunction (plan decision 14b), sorted, without `project_id` and
    /// without duplicates; empty (and omitted) otherwise. A reader must reach `project_id` and every
    /// project listed here ([`Self::projects`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also_projects: Vec<Uuid>,
    /// Projects the subject is shared with (PJ4S: a meeting shared with other projects), sorted,
    /// without duplicates; empty (and omitted) otherwise. They are **alternatives** to
    /// `project_id`: a reader reaches the subject through its home project or any of these, and
    /// still needs every [`also_projects`](Self::also_projects) ([`Self::audience`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shared_projects: Vec<Uuid>,
    /// The contacts (people and organizations, module `directory`) the event is about, sorted by
    /// id: each opens through its own openers in its own project, and a reader must open every
    /// one of them ([`ContactTerm`]). Empty (and omitted) when it is about none, and for a contact
    /// whose openers are not known: that one follows the CRM's rule.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contacts: Vec<ContactTerm>,
    /// The classes a reader needs besides what the terms in [`contacts`](Self::contacts) ask: the
    /// class of a contact's own row does not count for a reader whom an opener admits. Absent (and
    /// omitted) when that is every class, as for a snapshot of an older process.
    /// [`data_class`](Self::data_class) and [`data_classes`](Self::data_classes) keep them all, so
    /// a process that does not know this field asks for more, never for less.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub besides_contacts: Option<Vec<String>>,
}

/// What opens one contact an event is about (ADR-0126 section 9): the reader needs one of its
/// openers, in its own project (`wrapt_authz::contact_visible`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactTerm {
    /// The contact's entity id.
    pub id: Uuid,
    /// The contact's project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<Uuid>,
    /// Its openers.
    pub openers: Vec<Opener>,
}

/// Who may read a snapshot by project: one of `any_of` and every one of `all_of`
/// ([`AclSnapshot::audience`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectAudience {
    /// Alternatives: the home project and the shared projects. Empty when the subject has no
    /// project (and none shared).
    pub any_of: Vec<Uuid>,
    /// The conjunction: every one of these must also be reachable.
    pub all_of: Vec<Uuid>,
}

impl ProjectAudience {
    /// Whether a reader whose reachable projects satisfy `reaches` is inside the audience: it
    /// reaches at least one of `any_of` (when there is one) and every one of `all_of`. An audience
    /// with no project at all allows nobody; callers decide the project-less case themselves.
    pub fn allows(&self, reaches: impl Fn(Uuid) -> bool) -> bool {
        !self.any_of.is_empty()
            && self.any_of.iter().any(|p| reaches(*p))
            && self.all_of.iter().all(|p| reaches(*p))
    }
}

/// A class name in a snapshot that is not one of [`DataClass::ALL`]. Callers treat such a
/// snapshot as readable by the system only.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown data class `{0}`")]
pub struct UnknownClass(pub String);

/// Orders class names: known ones in the canonical order, then unknown ones by name.
fn class_rank(name: &str) -> (usize, &str) {
    let known = DataClass::ALL.iter().position(|c| c.as_str() == name);
    (known.unwrap_or(DataClass::ALL.len()), name)
}

/// Puts class names into that order, each once.
fn sort_classes(names: &mut Vec<String>) {
    names.sort_by(|x, y| class_rank(x).cmp(&class_rank(y)));
    names.dedup();
}

impl AclSnapshot {
    /// An organisation-wide snapshot without a data class.
    #[must_use]
    pub fn org() -> Self {
        Self {
            visibility: Visibility::Org,
            principals: Vec::new(),
            data_class: None,
            data_classes: Vec::new(),
            project_id: None,
            also_projects: Vec::new(),
            shared_projects: Vec::new(),
            contacts: Vec::new(),
            besides_contacts: None,
        }
    }

    /// A restricted snapshot for `principals`, without a data class.
    #[must_use]
    pub fn restricted(principals: Vec<Uuid>) -> Self {
        Self {
            visibility: Visibility::Restricted,
            principals,
            data_class: None,
            data_classes: Vec::new(),
            project_id: None,
            also_projects: Vec::new(),
            shared_projects: Vec::new(),
            contacts: Vec::new(),
            besides_contacts: None,
        }
    }

    /// This snapshot in `project` (ADR-0112); `None` leaves it without one.
    #[must_use]
    pub fn in_project(mut self, project: Option<Uuid>) -> Self {
        self.project_id = project;
        self.also_projects = Vec::new();
        self.shared_projects = Vec::new();
        self
    }

    /// This snapshot shared with `projects` (PJ4S): sorted, deduplicated, without the home
    /// project. Call after [`in_project`](Self::in_project).
    #[must_use]
    pub fn shared_with(mut self, projects: impl IntoIterator<Item = Uuid>) -> Self {
        let mut v: Vec<Uuid> = projects
            .into_iter()
            .filter(|p| Some(*p) != self.project_id)
            .collect();
        v.sort_unstable();
        v.dedup();
        self.shared_projects = v;
        self
    }

    /// This snapshot of the contact `id` itself, which `openers` open in the snapshot's project:
    /// its classes are the contact's own. `None` (openers that are not known) changes nothing.
    /// Call after [`in_project`](Self::in_project) and [`with_classes`](Self::with_classes).
    #[must_use]
    pub fn about_contact(mut self, id: Uuid, openers: Option<Vec<Opener>>) -> Self {
        if openers.is_some() {
            self.set_besides_contacts(Vec::new());
        }
        self.also_about_contact(id, openers)
    }

    /// This snapshot of an event that names the contact `id` too, in the snapshot's project. Its
    /// classes stay what they are, none of them that contact's.
    #[must_use]
    pub fn also_about_contact(mut self, id: Uuid, openers: Option<Vec<Opener>>) -> Self {
        if let Some(openers) = openers {
            self.contacts.retain(|c| c.id != id);
            self.contacts.push(ContactTerm {
                id,
                project: self.project_id,
                openers,
            });
            self.contacts.sort_by_key(|c| c.id);
        }
        self
    }

    /// Sets which of the snapshot's classes are no contact's; none is stored when all are.
    fn set_besides_contacts(&mut self, mut names: Vec<String>) {
        sort_classes(&mut names);
        self.besides_contacts = (names != self.class_names()).then_some(names);
    }

    /// The names behind [`classes_besides_contacts`](Self::classes_besides_contacts).
    fn names_besides_contacts(&self) -> Vec<String> {
        self.besides_contacts
            .clone()
            .unwrap_or_else(|| self.class_names())
    }

    /// The classes a reader must hold besides what the terms of the contacts ask: every one that
    /// [`required_classes`](Self::required_classes) lists, without a contact's own.
    ///
    /// # Errors
    /// [`UnknownClass`], as for [`required_classes`](Self::required_classes).
    pub fn classes_besides_contacts(&self) -> Result<DataClassSet, UnknownClass> {
        self.names_besides_contacts()
            .into_iter()
            .map(|n| n.parse::<DataClass>().map_err(|_| UnknownClass(n)))
            .collect()
    }

    /// The project audience: `any_of` is `project_id` and `shared_projects`, `all_of` is
    /// `also_projects`. With no shared projects it is `projects()` read as before: the home
    /// project must be reachable together with every other project of a conjunction.
    #[must_use]
    pub fn audience(&self) -> ProjectAudience {
        let mut any_of: Vec<Uuid> = self
            .project_id
            .iter()
            .chain(&self.shared_projects)
            .copied()
            .collect();
        any_of.sort_unstable();
        any_of.dedup();
        ProjectAudience {
            any_of,
            all_of: self.also_projects.clone(),
        }
    }

    /// Every project a reader must reach: `project_id` and `also_projects`, sorted, without
    /// duplicates. Empty when the subject has no project.
    #[must_use]
    pub fn projects(&self) -> Vec<Uuid> {
        let mut all: Vec<Uuid> = self
            .project_id
            .iter()
            .chain(&self.also_projects)
            .copied()
            .collect();
        all.sort_unstable();
        all.dedup();
        all
    }

    /// This snapshot with the subject's classes: `data_class` is the first class (none for the
    /// empty set) and `data_classes` lists all of them when there are two or more, else is empty.
    #[must_use]
    pub fn with_classes(mut self, classes: DataClassSet) -> Self {
        let names: Vec<String> = classes.iter().map(|c| c.as_str().to_owned()).collect();
        self.data_class = names.first().cloned();
        self.data_classes = if names.len() >= 2 { names } else { Vec::new() };
        self.besides_contacts = None;
        self
    }

    /// Every class name the snapshot carries (`data_class` and `data_classes`), known names in the
    /// canonical order followed by unknown names sorted, without duplicates. Unlike
    /// [`required_classes`](Self::required_classes) this keeps unknown names, so a stored copy
    /// loses nothing.
    #[must_use]
    pub fn class_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .data_class
            .iter()
            .chain(&self.data_classes)
            .cloned()
            .collect();
        sort_classes(&mut names);
        names
    }

    /// The classes a reader must hold: the union of `data_class` and `data_classes`.
    ///
    /// # Errors
    /// [`UnknownClass`] for a name that is not a known data class; callers treat that as readable
    /// by the system only.
    pub fn required_classes(&self) -> Result<DataClassSet, UnknownClass> {
        self.data_class
            .iter()
            .chain(&self.data_classes)
            .map(|n| n.parse::<DataClass>().map_err(|_| UnknownClass(n.clone())))
            .collect()
    }

    /// The snapshot of an event about two entities, readable only by viewers who can read both
    /// (plan D13). With `P` the principals listed on both:
    ///
    /// * both `org`: `org` with principals `P`;
    /// * otherwise: `restricted` with principals `P`;
    /// * data classes: the **union** of both sides' classes (`data_class` and `data_classes`),
    ///   known names in the canonical order followed by unknown names sorted; `data_class` is the
    ///   first of the union and `data_classes` lists it when it has two or more entries. Two
    ///   different classes therefore give a snapshot readable by whoever holds both and is on
    ///   both lists;
    /// * projects: the union of both sides' projects, so a reader must reach every one of them;
    /// * contacts: the terms of both sides, never merged into one: a reader must open every one;
    /// * the classes besides the contacts' own: the union of both sides', so that a class which one
    ///   side needs itself stays needed when it is also the class of a contact on the other.
    ///
    /// Soundness is the invariant: whoever reads the result under ADR-0009's predicate reads
    /// both inputs (every class of either input is required of the reader). The rule is
    /// conservative where the snapshot cannot say "not a guest and in a list". The function is
    /// commutative.
    #[must_use]
    pub fn conjunction(a: &Self, b: &Self) -> Self {
        let mut principals: Vec<Uuid> = a
            .principals
            .iter()
            .filter(|p| b.principals.contains(p))
            .copied()
            .collect();
        principals.sort_unstable();
        principals.dedup();
        let both_org = a.visibility == Visibility::Org && b.visibility == Visibility::Org;
        let visibility = if both_org {
            Visibility::Org
        } else {
            Visibility::Restricted
        };
        let mut names: Vec<String> = a
            .data_class
            .iter()
            .chain(&a.data_classes)
            .chain(&b.data_class)
            .chain(&b.data_classes)
            .cloned()
            .collect();
        sort_classes(&mut names);
        // projects: the union of both sides' (plan decision 14b); the smallest id is `project_id`
        let mut projects = a.projects();
        projects.extend(b.projects());
        projects.sort_unstable();
        projects.dedup();
        let mut projects = projects.into_iter();
        let project_id = projects.next();
        // the terms of the contacts: each keeps its own project and openers
        let mut contacts = a.contacts.clone();
        for term in &b.contacts {
            if !contacts.contains(term) {
                contacts.push(term.clone());
            }
        }
        contacts.sort_by(|x, y| (x.id, x.project, &x.openers).cmp(&(y.id, y.project, &y.openers)));
        let mut besides = a.names_besides_contacts();
        besides.extend(b.names_besides_contacts());
        let mut both = Self {
            visibility,
            principals,
            data_class: names.first().cloned(),
            data_classes: if names.len() >= 2 { names } else { Vec::new() },
            project_id,
            also_projects: projects.collect(),
            // alternatives of two subjects do not combine into one audience: a conjunction event
            // reaches only the projects both sides share
            shared_projects: Vec::new(),
            contacts,
            besides_contacts: None,
        };
        both.set_besides_contacts(besides);
        both
    }
}

/// A published or stored event, serialised as the ADR-0006 envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    /// The event id.
    pub id: EventId,
    /// `module.entity.verb`.
    #[serde(rename = "type")]
    pub event_type: String,
    /// The payload version (after upcasting, the newest version this binary knows).
    pub schema_version: u16,
    /// The database time of the writing transaction.
    pub occurred_at: Timestamp,
    /// Who acted.
    pub actor: Actor,
    /// What it is about.
    pub subject: Subject,
    /// The payload, a JSON object of at most 64 KB.
    pub payload: Value,
    /// Optional flat routing attributes of the subject (at most 1 KB).
    pub facets: Option<Map<String, Value>>,
    /// The event or command that caused this one.
    pub causation_id: Option<Uuid>,
    /// Groups everything one action caused.
    pub correlation_id: CorrelationId,
    /// The request's `Idempotency-Key`.
    pub client_key: Option<String>,
    /// The W3C trace context of the writing request.
    pub traceparent: Option<String>,
    /// The subject's visibility when the event happened.
    pub acl: AclSnapshot,
    /// The feed position; 0 for an event that is not published yet.
    pub feed_seq: i64,
    /// `false` when the type or version is unknown to this binary (plan D6). Not serialised.
    #[serde(skip, default = "known_by_default")]
    pub known: bool,
}

const fn known_by_default() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::collections::BTreeSet;

    const EXAMPLE: &str = r#"{
      "id": "0192d3c5-7a1e-7c3b-9f0e-2b4c6d8e0a11",
      "type": "tasks.task.updated",
      "schema_version": 1,
      "occurred_at": "2026-10-20T13:06:11.402Z",
      "actor": { "type": "agent", "user_id": "0192d3c5-7a1e-7c3b-9f0e-2b4c6d8e0a01",
                 "agent": { "kind": "thread", "ref": "TH-1", "grant_id": "0192d3c5-7a1e-7c3b-9f0e-2b4c6d8e0a02", "provider": "claude_code" } },
      "subject": { "ref": "T-205", "id": "0192d3c5-7a1e-7c3b-9f0e-2b4c6d8e0a03", "version": 13 },
      "payload": { "changes": { "status": { "from": "todo", "to": "doing" } } },
      "facets": { "status": "doing", "type": "dev" },
      "causation_id": "0192d3c5-7a1e-7c3b-9f0e-2b4c6d8e0a04",
      "correlation_id": "0192d3c5-7a1e-7c3b-9f0e-2b4c6d8e0a05",
      "client_key": "01JB0000000000000000000000",
      "traceparent": "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01",
      "acl": { "visibility": "org", "principals": [], "data_class": null },
      "feed_seq": 184223
    }"#;

    fn keys(v: &Value) -> BTreeSet<&str> {
        v.as_object()
            .unwrap_or_else(|| panic!("an object"))
            .keys()
            .map(String::as_str)
            .collect()
    }

    #[test]
    fn the_adr_example_round_trips_with_exactly_its_keys() {
        let want: Value = serde_json::from_str(EXAMPLE).unwrap();
        let event: Event = serde_json::from_str(EXAMPLE).unwrap();
        assert!(event.known);
        assert_eq!(event.event_type, "tasks.task.updated");
        assert_eq!(event.subject.reference.to_string(), "T-205");
        let got = serde_json::to_value(&event).unwrap();
        assert_eq!(keys(&got), keys(&want));
        assert_eq!(keys(&got["subject"]), keys(&want["subject"]));
        assert_eq!(keys(&got["acl"]), keys(&want["acl"]));
        assert_eq!(got, want);
        let back: Event = serde_json::from_value(got).unwrap();
        assert_eq!(back, event);
    }

    #[test]
    fn known_is_not_serialised_and_defaults_to_true() {
        let mut event: Event = serde_json::from_str(EXAMPLE).unwrap();
        event.known = false;
        let got = serde_json::to_value(&event).unwrap();
        assert!(got.get("known").is_none());
        let back: Event = serde_json::from_value(got).unwrap();
        assert!(back.known);
    }

    #[test]
    fn absent_options_serialise_as_null() {
        let mut event: Event = serde_json::from_str(EXAMPLE).unwrap();
        event.facets = None;
        event.causation_id = None;
        event.client_key = None;
        event.traceparent = None;
        event.subject.version = None;
        let got = serde_json::to_value(&event).unwrap();
        for k in ["facets", "causation_id", "client_key", "traceparent"] {
            assert_eq!(got[k], Value::Null, "{k}");
        }
        assert_eq!(got["subject"]["version"], Value::Null);
    }

    fn u(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    fn acl(vis: Visibility, ps: &[u128], dc: Option<&str>) -> AclSnapshot {
        AclSnapshot {
            visibility: vis,
            principals: ps.iter().copied().map(u).collect(),
            data_class: dc.map(str::to_owned),
            data_classes: Vec::new(),
            project_id: None,
            also_projects: Vec::new(),
            shared_projects: Vec::new(),
            contacts: Vec::new(),
            besides_contacts: None,
        }
    }

    #[test]
    fn a_snapshot_without_a_project_serialises_as_before() {
        // the golden of ADR-0006: no project keys at all
        let got = serde_json::to_string(&acl(Visibility::Org, &[1], Some("pii"))).unwrap();
        assert_eq!(
            got,
            r#"{"visibility":"org","principals":["00000000-0000-0000-0000-000000000001"],"data_class":"pii"}"#
        );
        let back: AclSnapshot = serde_json::from_str(&got).unwrap();
        assert_eq!((back.project_id, back.also_projects), (None, Vec::new()));
    }

    #[test]
    fn a_project_round_trips_and_in_project_sets_it() {
        let s = acl(Visibility::Org, &[], None).in_project(Some(u(7)));
        let json = serde_json::to_value(&s).unwrap();
        assert_eq!(json["project_id"], "00000000-0000-0000-0000-000000000007");
        assert!(json.get("also_projects").is_none());
        assert_eq!(serde_json::from_value::<AclSnapshot>(json).unwrap(), s);
        assert_eq!(s.projects(), vec![u(7)]);
        assert_eq!(s.in_project(None).projects(), Vec::<Uuid>::new());
    }

    #[test]
    fn shared_projects_round_trip_and_old_json_still_parses() {
        let s = acl(Visibility::Org, &[], None)
            .in_project(Some(u(7)))
            .shared_with([u(9), u(3), u(9), u(7)]);
        assert_eq!(s.shared_projects, vec![u(3), u(9)]);
        let json = serde_json::to_value(&s).unwrap();
        assert_eq!(json["shared_projects"].as_array().unwrap().len(), 2);
        assert_eq!(serde_json::from_value::<AclSnapshot>(json).unwrap(), s);
        // an old envelope has no key and reads as not shared; an unshared one omits the key
        let old = r#"{"visibility":"org","principals":[],"project_id":"00000000-0000-0000-0000-000000000007"}"#;
        let back: AclSnapshot = serde_json::from_str(old).unwrap();
        assert!(back.shared_projects.is_empty());
        let json = serde_json::to_value(back.shared_with([])).unwrap();
        assert!(json.get("shared_projects").is_none());
        // `projects()` stays the conjunction: shared projects are not in it
        assert_eq!(s.projects(), vec![u(7)]);
        // in_project drops stale shares
        assert!(s.in_project(Some(u(1))).shared_projects.is_empty());
    }

    /// A contact with a class of its own, which `analytics.pii` or `crm.pii` opens.
    fn classed_contact() -> AclSnapshot {
        let openers = [
            "meetings/meetings/crm.pii",
            "web-analytics/web/analytics.pii",
        ];
        acl(Visibility::Org, &[], Some("analytics.pii"))
            .about_contact(u(1), Some(openers.map(Opener::from).to_vec()))
    }

    fn besides(s: &AclSnapshot) -> Vec<&'static str> {
        let classes = s.classes_besides_contacts().unwrap();
        classes.iter().map(DataClass::as_str).collect()
    }

    #[test]
    fn a_contacts_own_class_is_told_apart_from_the_others() {
        let contact = classed_contact();
        assert_eq!(besides(&contact), [""; 0]);
        let json = serde_json::to_value(&contact).unwrap();
        assert_eq!(json["data_class"], "analytics.pii", "for an older process");
        assert_eq!(json["besides_contacts"], serde_json::json!([]));
        assert_eq!(
            serde_json::from_value::<AclSnapshot>(json.clone()).unwrap(),
            contact
        );
        // Without the field every class counts.
        let mut old = json;
        old.as_object_mut().unwrap().remove("besides_contacts");
        let old: AclSnapshot = serde_json::from_value(old).unwrap();
        assert_eq!(besides(&old), ["analytics.pii"]);
        // A contact without a class, and one whose openers are not known, say what they said.
        let term = Some(vec![Opener::from("crm/crm/")]);
        for plain in [
            acl(Visibility::Org, &[], None).about_contact(u(1), term.clone()),
            acl(Visibility::Org, &[], Some("analytics.pii")).about_contact(u(1), None),
        ] {
            assert_eq!(plain.besides_contacts, None);
        }
        // Another contact that the event of a first one names adds its term and nothing else.
        let two = acl(Visibility::Org, &[], Some("analytics.pii")).also_about_contact(u(2), term);
        assert_eq!(
            (two.contacts.len(), besides(&two)),
            (1, vec!["analytics.pii"])
        );
        // Classes that are set later are the event's own.
        let later = contact.with_classes([DataClass::CrmPii].into_iter().collect());
        assert_eq!(besides(&later), ["crm.pii"]);
    }

    #[test]
    fn a_conjunction_keeps_the_classes_that_are_no_contacts() {
        let contact = classed_contact();
        let task = |class| acl(Visibility::Org, &[], class);
        for (other, wanted) in [
            (task(None), &[][..]),
            (task(Some("revenue")), &["revenue"][..]),
            // The same class on the other side is that side's own.
            (task(Some("analytics.pii")), &["analytics.pii"][..]),
            (contact.clone(), &[][..]),
        ] {
            let both = AclSnapshot::conjunction(&contact, &other);
            assert_eq!(both, AclSnapshot::conjunction(&other, &contact));
            assert_eq!(besides(&both), wanted, "{other:?}");
            let all = both.required_classes().unwrap();
            assert!(all.contains(DataClass::AnalyticsPii), "{other:?}");
            // And once more, with a third one that names no contact.
            let three = AclSnapshot::conjunction(&both, &task(Some("crm.pii")));
            assert_eq!(besides(&three).len(), wanted.len() + 1, "{other:?}");
        }
    }

    #[test]
    fn the_audience_is_home_or_shared_and_every_also_project() {
        let reaches = |set: &'static [u128]| move |p: Uuid| set.iter().any(|n| u(*n) == p);
        let s = acl(Visibility::Org, &[], None)
            .in_project(Some(u(7)))
            .shared_with([u(9)]);
        assert!(s.audience().allows(reaches(&[7])));
        assert!(s.audience().allows(reaches(&[9])));
        assert!(s.audience().allows(reaches(&[7, 9])));
        assert!(!s.audience().allows(reaches(&[1])));
        // a conjunction still needs every also project
        let mut c = AclSnapshot::conjunction(
            &acl(Visibility::Org, &[], None).in_project(Some(u(3))),
            &acl(Visibility::Org, &[], None).in_project(Some(u(5))),
        );
        assert!(!c.audience().allows(reaches(&[3])));
        assert!(c.audience().allows(reaches(&[3, 5])));
        c.shared_projects = vec![u(9)];
        assert!(!c.audience().allows(reaches(&[9])));
        assert!(c.audience().allows(reaches(&[9, 5])));
        // no project, nothing shared: the audience allows nobody (callers handle project-less)
        assert!(!acl(Visibility::Org, &[], None).audience().allows(|_| true));
    }

    #[test]
    fn a_conjunction_unions_the_projects_commutatively() {
        let a = acl(Visibility::Org, &[], None).in_project(Some(u(9)));
        let b = acl(Visibility::Org, &[], None).in_project(Some(u(3)));
        let c = AclSnapshot::conjunction(&a, &b);
        assert_eq!(
            (c.project_id, c.also_projects.clone()),
            (Some(u(3)), vec![u(9)])
        );
        assert_eq!(c, AclSnapshot::conjunction(&b, &a));
        assert_eq!(c.projects(), vec![u(3), u(9)]);
        // the same project on both sides is one project
        let same = AclSnapshot::conjunction(&a, &a);
        assert_eq!(
            (same.project_id, same.also_projects),
            (Some(u(9)), Vec::new())
        );
        // one side without a project keeps the other's
        let none = acl(Visibility::Org, &[], None);
        assert_eq!(AclSnapshot::conjunction(&a, &none).projects(), vec![u(9)]);
        assert_eq!(AclSnapshot::conjunction(&none, &none).project_id, None);
        // a conjunction of conjunctions keeps every project
        let d = acl(Visibility::Org, &[], None).in_project(Some(u(5)));
        assert_eq!(
            AclSnapshot::conjunction(&c, &d).projects(),
            vec![u(3), u(5), u(9)]
        );
    }

    #[test]
    fn conjunction_cases() {
        use Visibility::{Org, Restricted};
        let cases = [
            // org / org: org with the common principals
            (
                acl(Org, &[1, 2], None),
                acl(Org, &[2, 3], None),
                acl(Org, &[2], None),
            ),
            (
                acl(Org, &[], None),
                acl(Org, &[], None),
                acl(Org, &[], None),
            ),
            // org / restricted: restricted with the common principals
            (
                acl(Org, &[], None),
                acl(Restricted, &[1], None),
                acl(Restricted, &[], None),
            ),
            (
                acl(Org, &[1], None),
                acl(Restricted, &[1, 2], None),
                acl(Restricted, &[1], None),
            ),
            // restricted / restricted, overlapping and disjoint
            (
                acl(Restricted, &[1, 2], None),
                acl(Restricted, &[2, 3], None),
                acl(Restricted, &[2], None),
            ),
            (
                acl(Restricted, &[1], None),
                acl(Restricted, &[2], None),
                acl(Restricted, &[], None),
            ),
            // one data class
            (
                acl(Org, &[], Some("pii")),
                acl(Org, &[], None),
                acl(Org, &[], Some("pii")),
            ),
            // equal classes
            (
                acl(Org, &[], Some("pii")),
                acl(Org, &[], Some("pii")),
                acl(Org, &[], Some("pii")),
            ),
            // different classes: the union (unknown names sorted), org kept, principals common
            (
                acl(Org, &[1], Some("pii")),
                acl(Org, &[1], Some("fin")),
                AclSnapshot {
                    data_classes: vec!["fin".to_owned(), "pii".to_owned()],
                    ..acl(Org, &[1], Some("fin"))
                },
            ),
            // duplicate principals collapse
            (
                acl(Restricted, &[1, 1], None),
                acl(Restricted, &[1], None),
                acl(Restricted, &[1], None),
            ),
        ];
        for (a, b, want) in cases {
            assert_eq!(AclSnapshot::conjunction(&a, &b), want, "{a:?} and {b:?}");
            assert_eq!(AclSnapshot::conjunction(&b, &a), want, "{b:?} and {a:?}");
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Role {
        Member,
        Guest,
        Admin,
    }

    #[derive(Debug, Clone)]
    struct Viewer {
        role: Role,
        principal_ids: BTreeSet<Uuid>,
        classes: BTreeSet<&'static str>,
    }

    /// The ADR-0009 predicate:
    /// `(dc is null or dc in classes) and ((vis = org and role <> guest) or principals && ids)`.
    fn read(e: &AclSnapshot, v: &Viewer) -> bool {
        let class_ok = e
            .data_class
            .iter()
            .chain(&e.data_classes)
            .all(|c| v.classes.contains(c.as_str()));
        let list = e.principals.iter().any(|p| v.principal_ids.contains(p));
        class_ok && ((e.visibility == Visibility::Org && v.role != Role::Guest) || list)
    }

    const CLASSES: [&str; 2] = ["pii", "fin"];

    fn acl_strategy() -> impl Strategy<Value = AclSnapshot> {
        (
            prop::bool::ANY,
            prop::collection::vec(0u128..4, 0..4),
            prop::option::of(0usize..2),
        )
            .prop_map(|(org, ps, dc)| AclSnapshot {
                visibility: if org {
                    Visibility::Org
                } else {
                    Visibility::Restricted
                },
                principals: ps.into_iter().map(u).collect(),
                data_class: dc.map(|i| CLASSES[i].to_owned()),
                data_classes: Vec::new(),
                project_id: None,
                also_projects: Vec::new(),
                shared_projects: Vec::new(),
                contacts: Vec::new(),
                besides_contacts: None,
            })
    }

    fn viewer_strategy() -> impl Strategy<Value = Viewer> {
        (
            prop::sample::select(vec![Role::Member, Role::Guest, Role::Admin]),
            prop::collection::btree_set(0u128..4, 0..5),
            prop::collection::btree_set(0usize..2, 0..3),
        )
            .prop_map(|(role, ids, classes)| Viewer {
                role,
                principal_ids: ids.into_iter().map(u).collect(),
                classes: classes.into_iter().map(|i| CLASSES[i]).collect(),
            })
    }

    fn needed_class_held(a: &AclSnapshot, b: &AclSnapshot, v: &Viewer) -> bool {
        [a, b]
            .iter()
            .filter_map(|e| e.data_class.as_deref())
            .all(|c| v.classes.contains(c))
    }

    proptest! {
        #[test]
        fn conjunction_is_sound_commutative_and_exact_where_it_can_be(
            a in acl_strategy(),
            b in acl_strategy(),
            v in viewer_strategy(),
        ) {
            let c = AclSnapshot::conjunction(&a, &b);
            prop_assert_eq!(&c, &AclSnapshot::conjunction(&b, &a));

            // Soundness, for all pairs.
            if read(&c, &v) {
                prop_assert!(read(&a, &v) && read(&b, &v), "{c:?} readable but not both inputs");
            }

            // Exactness for org/org: a member who reads both reads the conjunction.
            if a.visibility == Visibility::Org
                && b.visibility == Visibility::Org
                && v.role != Role::Guest
                && read(&a, &v)
                && read(&b, &v)
            {
                prop_assert!(read(&c, &v), "member reads both org inputs but not {c:?}");
            }
            // Exactness for principals listed on both: they read the conjunction when they
            // hold the needed classes.
            let both_lists = a
                .principals
                .iter()
                .any(|p| b.principals.contains(p) && v.principal_ids.contains(p));
            if both_lists && needed_class_held(&a, &b, &v) {
                prop_assert!(read(&c, &v), "listed on both but cannot read {c:?}");
            }
        }
    }

    #[test]
    fn different_classes_are_readable_by_a_member_holding_both_and_nobody_else() {
        let a = acl(Visibility::Org, &[1], Some("pii"));
        let b = acl(Visibility::Org, &[1], Some("fin"));
        let c = AclSnapshot::conjunction(&a, &b);
        let v = Viewer {
            role: Role::Member,
            principal_ids: [u(1)].into_iter().collect(),
            classes: ["pii", "fin"].into_iter().collect(),
        };
        assert!(read(&a, &v) && read(&b, &v));
        assert!(read(&c, &v));
        let one = Viewer {
            classes: ["pii"].into_iter().collect(),
            ..v
        };
        assert!(read(&a, &one) && !read(&b, &one));
        assert!(!read(&c, &one));
    }

    #[test]
    fn the_model_matches_the_adr_predicate_on_examples() {
        let guest = Viewer {
            role: Role::Guest,
            principal_ids: [u(1)].into_iter().collect(),
            classes: BTreeSet::new(),
        };
        assert!(!read(&acl(Visibility::Org, &[], None), &guest));
        assert!(read(&acl(Visibility::Restricted, &[1], None), &guest));
        assert!(!read(
            &acl(Visibility::Restricted, &[1], Some("pii")),
            &guest
        ));
    }
}
