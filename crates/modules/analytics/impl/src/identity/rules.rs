//! The merge rules of ADR-0062 as a pure state machine (plan DT3 D20): no IO, so a property test
//! can run thousands of identify, alias and reset sequences.
//!
//! The job loads the part of the graph a batch touches into a [`Graph`], feeds the batch's
//! [`Observation`]s to a [`Resolver`] in time order and writes the resulting [`Change`]s.
//!
//! * Rule 1, **identify**: an unlinked anonymous id A is linked to the canonical person of U.
//! * Rule 2: A already linked to another user is **not** relinked; a conflict is counted.
//! * Rule 3, **alias** (`previous_id` P, `user_id` U): as identify.
//! * Rule 5, **reset**: nothing here; the SDK takes a new anonymous id.
//! * Rule 6: `alias('email:…', U)` merges the email-only person into U and re-points everything
//!   that pointed at it (the override graph stays flat).
//!
//! A link to an email-only person is a placeholder, not a user: a later identify with a real user
//! id upgrades it (the anonymous id is relinked to the user, the email person is not merged: only
//! an explicit alias does that).

#[cfg(test)]
use std::collections::BTreeMap;
use std::collections::HashMap;

use uuid::Uuid;
use wrapt_analytics_ingest::ids::person_id_for_user;

/// The prefix of an email-only user id (rule 6).
pub const EMAIL_PREFIX: &str = "email:";

/// How a link was learned (`analytics.identity_link.source`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkSource {
    /// An `$identify`, or an event carrying both ids.
    Identify,
    /// An `$alias`.
    Alias,
}

impl LinkSource {
    /// The stored name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Identify => "identify",
            Self::Alias => "alias",
        }
    }
}

/// A fact read from an event, in event-time order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Observation {
    /// A user id was seen (a trait row, a group): make sure the person exists.
    Person {
        /// Identity namespace.
        namespace: String,
        /// User id.
        user_id: String,
        /// Event time, ms.
        at_ms: i64,
    },
    /// Rule 1: anonymous id and user id seen together.
    Identify {
        /// Identity namespace.
        namespace: String,
        /// Anonymous id.
        anonymous_id: String,
        /// User id.
        user_id: String,
        /// Event time, ms.
        at_ms: i64,
    },
    /// Rules 3 and 6: `previous_id` is an anonymous id or an `email:…` person key.
    Alias {
        /// Identity namespace.
        namespace: String,
        /// The previous id.
        previous_id: String,
        /// The user id.
        user_id: String,
        /// Event time, ms.
        at_ms: i64,
    },
}

impl Observation {
    /// The namespace.
    #[must_use]
    pub fn namespace(&self) -> &str {
        match self {
            Self::Person { namespace, .. }
            | Self::Identify { namespace, .. }
            | Self::Alias { namespace, .. } => namespace,
        }
    }
}

/// A person known to the batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonState {
    /// Identity namespace.
    pub namespace: String,
    /// User id.
    pub user_id: String,
    /// The person this one was merged into.
    pub merged_into: Option<Uuid>,
}

/// A link known to the batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkState {
    /// The person the anonymous id points at.
    pub person_id: Uuid,
    /// The weekly compaction dropped the override.
    pub compacted: bool,
}

/// The part of the identity graph a batch touches.
#[derive(Debug, Clone, Default)]
pub struct Graph {
    /// Persons by id.
    pub persons: HashMap<Uuid, PersonState>,
    /// Links by `(namespace, anonymous_id)`.
    pub links: HashMap<(String, String), LinkState>,
}

/// What the job must write, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// A new person.
    Person {
        /// Identity namespace.
        namespace: String,
        /// User id.
        user_id: String,
        /// The deterministic person id.
        person_id: Uuid,
        /// Event time, ms.
        at_ms: i64,
    },
    /// A link was created or replaced (relink, upgrade, flatten, compaction restore).
    Link {
        /// Identity namespace.
        namespace: String,
        /// Anonymous id.
        anonymous_id: String,
        /// The canonical person it now points at.
        person_id: Uuid,
        /// How it was learned.
        source: LinkSource,
        /// Event time, ms.
        at_ms: i64,
    },
    /// `from` was merged into `to` (rule 6); `to` is canonical.
    Merge {
        /// Identity namespace.
        namespace: String,
        /// The merged person.
        from_person: Uuid,
        /// The canonical person.
        to_person: Uuid,
        /// Event time, ms.
        at_ms: i64,
    },
}

/// Applies observations to a [`Graph`].
#[derive(Debug)]
pub struct Resolver {
    graph: Graph,
    changes: Vec<Change>,
    /// Rule 2 conflicts counted so far.
    pub conflicts: u64,
}

impl Resolver {
    /// A resolver over the loaded graph.
    #[must_use]
    pub fn new(graph: Graph) -> Self {
        Self {
            graph,
            changes: Vec::new(),
            conflicts: 0,
        }
    }

    /// The graph after the observations.
    #[cfg(test)]
    #[must_use]
    pub fn graph(&self) -> &Graph {
        &self.graph
    }

    /// The changes to write, in order.
    #[must_use]
    pub fn into_changes(self) -> (Vec<Change>, u64) {
        (self.changes, self.conflicts)
    }

    fn ensure_person(&mut self, namespace: &str, user_id: &str, at_ms: i64) -> Uuid {
        let id = person_id_for_user(namespace, user_id);
        self.graph.persons.entry(id).or_insert_with(|| {
            self.changes.push(Change::Person {
                namespace: namespace.to_owned(),
                user_id: user_id.to_owned(),
                person_id: id,
                at_ms,
            });
            PersonState {
                namespace: namespace.to_owned(),
                user_id: user_id.to_owned(),
                merged_into: None,
            }
        });
        id
    }

    /// Follows `merged_into` to the canonical person (a cycle or an unknown target stops at the
    /// last known person).
    fn canonical(&self, mut id: Uuid) -> Uuid {
        for _ in 0..16 {
            match self.graph.persons.get(&id).and_then(|p| p.merged_into) {
                Some(next) if next != id => id = next,
                _ => break,
            }
        }
        id
    }

    /// The canonical person of `id` after the merges the graph knows.
    #[must_use]
    pub fn canonical_of(&self, id: Uuid) -> Uuid {
        self.canonical(id)
    }

    fn is_email_person(&self, id: Uuid) -> bool {
        self.graph
            .persons
            .get(&id)
            .is_some_and(|p| p.user_id.starts_with(EMAIL_PREFIX))
    }

    /// Feeds one observation.
    pub fn observe(&mut self, observation: &Observation) {
        match observation {
            Observation::Person {
                namespace,
                user_id,
                at_ms,
            } => {
                if !user_id.is_empty() {
                    self.ensure_person(namespace, user_id, *at_ms);
                }
            }
            Observation::Identify {
                namespace,
                anonymous_id,
                user_id,
                at_ms,
            } => self.link(
                namespace,
                anonymous_id,
                user_id,
                LinkSource::Identify,
                *at_ms,
            ),
            Observation::Alias {
                namespace,
                previous_id,
                user_id,
                at_ms,
            } => {
                if previous_id.starts_with(EMAIL_PREFIX) {
                    self.merge_email(namespace, previous_id, user_id, *at_ms);
                } else {
                    self.link(namespace, previous_id, user_id, LinkSource::Alias, *at_ms);
                }
            }
        }
    }

    fn link(
        &mut self,
        namespace: &str,
        anonymous_id: &str,
        user_id: &str,
        source: LinkSource,
        at_ms: i64,
    ) {
        if user_id.is_empty() {
            return;
        }
        let user = self.ensure_person(namespace, user_id, at_ms);
        if anonymous_id.is_empty() {
            return;
        }
        let target = self.canonical(user);
        let key = (namespace.to_owned(), anonymous_id.to_owned());
        let write = match self.graph.links.get(&key).cloned() {
            None => true,
            Some(existing) => {
                let current = self.canonical(existing.person_id);
                if current == target {
                    // Already linked to this user (rule 1 is idempotent). A compacted link
                    // comes back with a new version (plan D22).
                    existing.compacted || existing.person_id != target
                } else if self.is_email_person(current) {
                    true
                } else {
                    // Rule 2: a shared device without reset(). History stays with the first user.
                    self.conflicts += 1;
                    false
                }
            }
        };
        if write {
            self.graph.links.insert(
                key,
                LinkState {
                    person_id: target,
                    compacted: false,
                },
            );
            self.changes.push(Change::Link {
                namespace: namespace.to_owned(),
                anonymous_id: anonymous_id.to_owned(),
                person_id: target,
                source,
                at_ms,
            });
        }
    }

    /// Rule 6: merge the email person into the canonical person of `user_id`, flattening.
    fn merge_email(&mut self, namespace: &str, email_key: &str, user_id: &str, at_ms: i64) {
        if user_id.is_empty() || user_id.starts_with(EMAIL_PREFIX) {
            return;
        }
        let from = self.ensure_person(namespace, email_key, at_ms);
        let user = self.ensure_person(namespace, user_id, at_ms);
        let target = self.canonical(user);
        let from_canonical = self.canonical(from);
        if from_canonical == target {
            return;
        }
        if from_canonical != from {
            // Already merged into someone else: an email belongs to one person.
            self.conflicts += 1;
            return;
        }
        if let Some(p) = self.graph.persons.get_mut(&from) {
            p.merged_into = Some(target);
        }
        self.changes.push(Change::Merge {
            namespace: namespace.to_owned(),
            from_person: from,
            to_person: target,
            at_ms,
        });
        // Flatten: persons merged into `from` and links pointing at it now point at `target`.
        let moved_persons: Vec<Uuid> = self
            .graph
            .persons
            .iter()
            .filter(|(id, p)| **id != from && p.merged_into == Some(from))
            .map(|(id, _)| *id)
            .collect();
        for id in moved_persons {
            if let Some(p) = self.graph.persons.get_mut(&id) {
                p.merged_into = Some(target);
            }
            self.changes.push(Change::Merge {
                namespace: namespace.to_owned(),
                from_person: id,
                to_person: target,
                at_ms,
            });
        }
        let mut moved_links: Vec<(String, String)> = self
            .graph
            .links
            .iter()
            .filter(|((ns, _), l)| ns == namespace && l.person_id == from)
            .map(|(k, _)| k.clone())
            .collect();
        moved_links.sort();
        for key in moved_links {
            if let Some(l) = self.graph.links.get_mut(&key) {
                l.person_id = target;
                l.compacted = false;
            }
            self.changes.push(Change::Link {
                namespace: namespace.to_owned(),
                anonymous_id: key.1,
                person_id: target,
                source: LinkSource::Alias,
                at_ms,
            });
        }
    }
}

/// The distinct non-email canonical user ids an anonymous id has pointed at, from a change log
/// (used by tests).
#[cfg(test)]
fn users_per_anonymous(
    graph: &Graph,
    changes: &[Change],
) -> BTreeMap<(String, String), Vec<String>> {
    let mut out: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    for c in changes {
        if let Change::Link {
            namespace,
            anonymous_id,
            person_id,
            ..
        } = c
            && let Some(p) = graph.persons.get(person_id)
            && !p.user_id.starts_with(EMAIL_PREFIX)
        {
            let list = out
                .entry((namespace.clone(), anonymous_id.clone()))
                .or_default();
            if !list.contains(&p.user_id) {
                list.push(p.user_id.clone());
            }
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    const NS: &str = "acme.example";

    fn identify(a: &str, u: &str) -> Observation {
        Observation::Identify {
            namespace: NS.into(),
            anonymous_id: a.into(),
            user_id: u.into(),
            at_ms: 1,
        }
    }

    fn alias(p: &str, u: &str) -> Observation {
        Observation::Alias {
            namespace: NS.into(),
            previous_id: p.into(),
            user_id: u.into(),
            at_ms: 1,
        }
    }

    fn run(obs: &[Observation]) -> Resolver {
        let mut r = Resolver::new(Graph::default());
        for o in obs {
            r.observe(o);
        }
        r
    }

    fn link_target(r: &Resolver, a: &str) -> Option<Uuid> {
        r.graph()
            .links
            .get(&(NS.to_owned(), a.to_owned()))
            .map(|l| l.person_id)
    }

    #[test]
    fn rule_1_links_an_unlinked_anonymous_id_to_the_user() {
        let r = run(&[identify("a1", "u1")]);
        assert_eq!(link_target(&r, "a1"), Some(person_id_for_user(NS, "u1")));
        assert_eq!(r.conflicts, 0);
    }

    #[test]
    fn rule_1_is_idempotent() {
        let r = run(&[identify("a1", "u1"), identify("a1", "u1")]);
        let (changes, conflicts) = r.into_changes();
        let links = changes
            .iter()
            .filter(|c| matches!(c, Change::Link { .. }))
            .count();
        assert_eq!((links, conflicts), (1, 0));
    }

    #[test]
    fn rule_2_does_not_relink_and_counts_a_conflict() {
        let r = run(&[identify("a1", "u1"), identify("a1", "u2")]);
        assert_eq!(link_target(&r, "a1"), Some(person_id_for_user(NS, "u1")));
        assert_eq!(r.conflicts, 1);
    }

    #[test]
    fn rule_3_alias_links_like_identify() {
        let r = run(&[alias("a1", "u1")]);
        assert_eq!(link_target(&r, "a1"), Some(person_id_for_user(NS, "u1")));
        let (changes, _) = r.into_changes();
        assert!(changes.iter().any(|c| matches!(
            c,
            Change::Link {
                source: LinkSource::Alias,
                ..
            }
        )));
    }

    #[test]
    fn rule_6_merges_the_email_person_and_flattens_its_links() {
        let email = "email:abcd";
        let r = run(&[identify("a1", email), alias(email, "u1")]);
        let (changes, _) = r.into_changes();
        assert!(changes.iter().any(|c| matches!(
            c,
            Change::Merge { from_person, to_person, .. }
                if *from_person == person_id_for_user(NS, email)
                    && *to_person == person_id_for_user(NS, "u1")
        )));
        // a1 was linked to the email person; the merge re-points it at u1.
        let last_link = changes
            .iter()
            .rev()
            .find_map(|c| match c {
                Change::Link {
                    anonymous_id,
                    person_id,
                    ..
                } if anonymous_id == "a1" => Some(*person_id),
                _ => None,
            })
            .unwrap();
        assert_eq!(last_link, person_id_for_user(NS, "u1"));
    }

    #[test]
    fn identify_after_an_email_link_upgrades_it_without_a_conflict() {
        let r = run(&[identify("a1", "email:abcd"), identify("a1", "u1")]);
        assert_eq!(link_target(&r, "a1"), Some(person_id_for_user(NS, "u1")));
        assert_eq!(r.conflicts, 0);
    }

    #[test]
    fn a_compacted_link_is_written_again_for_the_same_user() {
        let mut graph = Graph::default();
        let u = person_id_for_user(NS, "u1");
        graph.persons.insert(
            u,
            PersonState {
                namespace: NS.into(),
                user_id: "u1".into(),
                merged_into: None,
            },
        );
        graph.links.insert(
            (NS.into(), "a1".into()),
            LinkState {
                person_id: u,
                compacted: true,
            },
        );
        let mut r = Resolver::new(graph);
        r.observe(&identify("a1", "u1"));
        let (changes, conflicts) = r.into_changes();
        assert_eq!(conflicts, 0);
        assert_eq!(changes.len(), 1);
    }

    #[derive(Debug, Clone)]
    enum Step {
        Identify { device: usize, user: usize },
        Alias { device: usize, user: usize },
        EmailAlias { email: usize, user: usize },
        EmailIdentify { device: usize, email: usize },
        Reset { device: usize },
    }

    fn step() -> impl Strategy<Value = Step> {
        prop_oneof![
            (0..4usize, 0..5usize).prop_map(|(device, user)| Step::Identify { device, user }),
            (0..4usize, 0..5usize).prop_map(|(device, user)| Step::Alias { device, user }),
            (0..3usize, 0..5usize).prop_map(|(email, user)| Step::EmailAlias { email, user }),
            (0..4usize, 0..3usize)
                .prop_map(|(device, email)| Step::EmailIdentify { device, email }),
            (0..4usize).prop_map(|device| Step::Reset { device }),
        ]
    }

    proptest! {
        // Random identify, alias and reset sequences across devices never link an anonymous id
        // to two user ids, and the override graph stays flat.
        #[test]
        fn no_sequence_links_two_user_ids(steps in proptest::collection::vec(step(), 1..60)) {
            let mut generation = [0usize; 4];
            let mut r = Resolver::new(Graph::default());
            for s in &steps {
                let anon = |device: usize, generation: &[usize; 4]| format!("dev{device}-{}", generation[device]);
                let obs = match s {
                    Step::Identify { device, user } => identify(&anon(*device, &generation), &format!("user{user}")),
                    Step::Alias { device, user } => alias(&anon(*device, &generation), &format!("user{user}")),
                    Step::EmailAlias { email, user } => alias(&format!("email:{email:064x}"), &format!("user{user}")),
                    Step::EmailIdentify { device, email } => identify(&anon(*device, &generation), &format!("email:{email:064x}")),
                    Step::Reset { device } => { generation[*device] += 1; continue; }
                };
                r.observe(&obs);
            }
            let graph = r.graph().clone();
            let (changes, _) = r.into_changes();
            for ((_, anon), users) in users_per_anonymous(&graph, &changes) {
                prop_assert!(users.len() <= 1, "{anon} linked to {users:?}");
            }
            // Flat: no link points at a merged person, no person is merged into a merged person.
            for l in graph.links.values() {
                prop_assert!(graph.persons.get(&l.person_id).is_none_or(|p| p.merged_into.is_none()));
            }
            for p in graph.persons.values() {
                if let Some(target) = p.merged_into {
                    prop_assert!(graph.persons.get(&target).is_none_or(|t| t.merged_into.is_none()));
                }
            }
        }
    }
}
