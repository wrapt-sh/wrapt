//! A19b: the C15 privacy handler over fake ports (plan D26): visitor ids are erased
//! directly, other identifiers go through the expander, and an erasure never reports completion
//! for identifiers it cannot expand while exposures can exist.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_ab::{
    AbPrivacy, ExpandedKeys, ExposureRow, ExposureSubjects, SubjectExpander, SubjectKeys,
    UnitSelector, privacy_entry,
};
use wrapt_ab_api::AbError;
use wrapt_core::{Ctx, Timestamp};
use wrapt_privacy_api::{
    EraseAction, EraseMode, LegalHolds, PrivacyCtx, PrivacyError, PrivacyHandler,
    SubjectIdentifiers, SubjectKind,
};

use crate::support::Fx;

const STORE: &str = "clickhouse:experiments.exposures_first";

#[derive(Default)]
struct FakeSubjects {
    rows: Mutex<Vec<ExposureRow>>,
    asked: Mutex<Vec<Vec<UnitSelector>>>,
    erased: Mutex<Vec<Vec<UnitSelector>>>,
}

fn matches(sel: &UnitSelector, row: &ExposureRow) -> bool {
    sel.unit_type == row.unit_type
        && sel.namespace.as_ref().is_none_or(|n| *n == row.namespace)
        && sel.unit_ids.contains(&row.unit_id)
}

#[async_trait]
impl ExposureSubjects for FakeSubjects {
    async fn namespaces(&self) -> Result<BTreeSet<String>, AbError> {
        Ok(self
            .rows
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.namespace.clone())
            .collect())
    }
    async fn find(&self, units: &[UnitSelector]) -> Result<Vec<ExposureRow>, AbError> {
        self.asked.lock().unwrap().push(units.to_vec());
        Ok(self
            .rows
            .lock()
            .unwrap()
            .iter()
            .filter(|r| units.iter().any(|u| matches(u, r)))
            .cloned()
            .collect())
    }
    async fn erase(&self, units: &[UnitSelector]) -> Result<u64, AbError> {
        self.erased.lock().unwrap().push(units.to_vec());
        let mut rows = self.rows.lock().unwrap();
        let before = rows.len();
        rows.retain(|r| !units.iter().any(|u| matches(u, r)));
        Ok((before - rows.len()) as u64)
    }
}

#[derive(Default)]
struct FakeExpander {
    answer: Mutex<Option<ExpandedKeys>>,
    seen: Mutex<Vec<SubjectKeys>>,
}

#[async_trait]
impl SubjectExpander for FakeExpander {
    async fn expand(&self, _: &Ctx, subject: &SubjectKeys) -> Result<ExpandedKeys, AbError> {
        self.seen.lock().unwrap().push(subject.clone());
        self.answer
            .lock()
            .unwrap()
            .clone()
            .ok_or(AbError::Unavailable)
    }
}

fn row(key: &str, unit_type: &str, ns: &str, unit: &str, variant: &str) -> ExposureRow {
    ExposureRow {
        experiment_key: key.into(),
        phase: 1,
        unit_type: unit_type.into(),
        namespace: ns.into(),
        unit_id: unit.into(),
        first_exposure_at: Timestamp::from_microsecond(1_790_812_800_000_000).unwrap(),
        variant: variant.into(),
    }
}

struct World {
    fx: Fx,
    subjects: Arc<FakeSubjects>,
    expander: Arc<FakeExpander>,
    handler: AbPrivacy,
}

async fn world(rows: Vec<ExposureRow>, expansion: Option<ExpandedKeys>) -> World {
    let fx = Fx::new().await;
    let subjects = Arc::new(FakeSubjects {
        rows: Mutex::new(rows),
        ..Default::default()
    });
    let expander = Arc::new(FakeExpander {
        answer: Mutex::new(expansion),
        ..Default::default()
    });
    let handler = AbPrivacy::new(fx.deps.db.clone(), subjects.clone(), expander.clone());
    World {
        fx,
        subjects,
        expander,
        handler,
    }
}

impl World {
    fn cx(&self) -> PrivacyCtx {
        PrivacyCtx::system(
            "ab",
            self.fx.clock.clone(),
            LegalHolds::empty(),
            Some(Uuid::now_v7()),
        )
    }
}

fn visitor(id: &str) -> SubjectIdentifiers {
    let mut s = SubjectIdentifiers::new(SubjectKind::Visitor);
    s.visitor_ids.push(id.into());
    s
}

fn person() -> SubjectIdentifiers {
    let mut s = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    s.emails.push("ada@acme.example".into());
    s
}

fn ids(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

#[tokio::test]
async fn a_visitor_id_is_found_exported_and_erased_without_the_expander() {
    let w = world(
        vec![
            row("AB-1", "visitor", "acme.example", "v-1", "B"),
            row("AB-2", "visitor", "other.example", "v-1", "A"),
            row("AB-1", "visitor", "acme.example", "v-2", "A"),
        ],
        None,
    )
    .await;
    let key = w.fx.ready().await;
    // The title comes from the registry for a known experiment key.
    w.subjects
        .rows
        .lock()
        .unwrap()
        .push(row(&key, "visitor", "acme.example", "v-1", "B"));
    let found = w.handler.find(&w.cx(), &visitor("v-1")).await.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].store, STORE);
    assert_eq!(found[0].relation, "visitor");
    assert_eq!(found[0].count, 3);
    let bundle = w.handler.export(&w.cx(), &visitor("v-1")).await.unwrap();
    assert_eq!(bundle.module, "ab");
    assert_eq!(bundle.sections.len(), 1);
    let rows = &bundle.sections[0].rows;
    assert_eq!(rows.len(), 3);
    let known = rows
        .iter()
        .find(|r| r.data["experiment_key"] == key)
        .unwrap();
    assert_eq!(known.data["unit_type"], "visitor");
    assert_eq!(known.data["phase"], 1);
    assert_eq!(known.data["variant"], "B");
    assert!(known.data["experiment_title"].is_string(), "{known:?}");
    assert!(known.data["first_exposure_at"].is_string());
    assert!(known.acl.is_some());
    let report = w
        .handler
        .erase(&w.cx(), &visitor("v-1"), EraseMode::Delete)
        .await
        .unwrap();
    let deleted: u64 = report
        .entries
        .iter()
        .filter(|e| e.store == STORE && e.action == EraseAction::Deleted)
        .map(|e| e.count)
        .sum();
    assert_eq!(deleted, 3);
    assert!(report.pending.is_empty());
    assert_eq!(w.subjects.rows.lock().unwrap().len(), 1, "v-2 stays");
    assert!(
        w.expander.seen.lock().unwrap().is_empty(),
        "no expansion for a visitor id"
    );
    // Again: nothing left, nothing to report.
    let report = w
        .handler
        .erase(&w.cx(), &visitor("v-1"), EraseMode::Delete)
        .await
        .unwrap();
    assert!(report.entries.is_empty());
}

#[tokio::test]
async fn expanded_user_and_visitor_ids_are_mapped_by_unit_type_and_namespace() {
    let expansion = ExpandedKeys {
        user_ids: BTreeMap::from([("acme.example".to_owned(), ids(&["u-ada"]))]),
        anonymous_ids: BTreeMap::from([("acme.example".to_owned(), ids(&["a1", "a2"]))]),
    };
    let w = world(
        vec![
            row("AB-1", "user", "acme.example", "u-ada", "B"),
            row("AB-1", "visitor", "acme.example", "a1", "A"),
            row("AB-1", "visitor", "acme.example", "a2", "B"),
            row("AB-1", "visitor", "other.example", "a1", "B"),
            row("AB-1", "user", "acme.example", "u-bob", "B"),
        ],
        Some(expansion),
    )
    .await;
    let mut s = person();
    s.user_ids.push(Uuid::from_u128(7));
    s.person_refs.push("P-12".into());
    s.visitor_ids.push("a9".into());
    let report = w
        .handler
        .erase(&w.cx(), &s, EraseMode::Delete)
        .await
        .unwrap();
    let seen = w.expander.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].emails, ["ada@acme.example"]);
    assert_eq!(seen[0].person_refs, ["P-12"]);
    assert_eq!(
        seen[0].user_ids,
        [Uuid::from_u128(7).hyphenated().to_string()]
    );
    let deleted: u64 = report.entries.iter().map(|e| e.count).sum();
    assert_eq!(deleted, 3);
    let left: Vec<String> = w
        .subjects
        .rows
        .lock()
        .unwrap()
        .iter()
        .map(|r| format!("{}:{}:{}", r.unit_type, r.namespace, r.unit_id))
        .collect();
    assert_eq!(
        left,
        ["visitor:other.example:a1", "user:acme.example:u-bob"]
    );
    // The direct visitor id is erased in every namespace.
    let erased = w.subjects.erased.lock().unwrap().clone();
    assert!(
        erased[0].iter().any(|u| u.unit_type == "visitor"
            && u.namespace.is_none()
            && u.unit_ids.contains("a9"))
    );
}

#[tokio::test]
async fn an_unexpandable_subject_with_exposures_is_unavailable_never_complete() {
    let w = world(
        vec![row("AB-1", "user", "acme.example", "u-ada", "B")],
        None,
    )
    .await;
    for subject in [
        person(),
        {
            let mut s = SubjectIdentifiers::new(SubjectKind::Staff);
            s.user_ids.push(Uuid::from_u128(1));
            s
        },
        {
            let mut s = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
            s.person_refs.push("P-3".into());
            s
        },
    ] {
        assert!(matches!(
            w.handler.find(&w.cx(), &subject).await,
            Err(PrivacyError::Unavailable(_))
        ));
        assert!(matches!(
            w.handler.export(&w.cx(), &subject).await,
            Err(PrivacyError::Unavailable(_))
        ));
        assert!(matches!(
            w.handler.erase(&w.cx(), &subject, EraseMode::Delete).await,
            Err(PrivacyError::Unavailable(_))
        ));
    }
    assert!(
        w.subjects.erased.lock().unwrap().is_empty(),
        "nothing deleted on a failure"
    );
    assert_eq!(w.subjects.rows.lock().unwrap().len(), 1);
    // A visitor id alone never needs the expander, even now.
    assert!(
        w.handler
            .find(&w.cx(), &visitor("zz"))
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn the_same_subject_completes_when_no_exposure_can_exist() {
    let w = world(Vec::new(), None).await;
    assert!(w.handler.find(&w.cx(), &person()).await.unwrap().is_empty());
    assert!(
        w.handler
            .export(&w.cx(), &person())
            .await
            .unwrap()
            .sections
            .is_empty()
    );
    let report = w
        .handler
        .erase(&w.cx(), &person(), EraseMode::Delete)
        .await
        .unwrap();
    assert!(report.entries.is_empty() && report.pending.is_empty());
    assert!(w.expander.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn only_the_system_may_call_the_handler() {
    let w = world(Vec::new(), None).await;
    let cx = PrivacyCtx {
        ctx: w.fx.cx(crate::support::member(1)),
        holds: LegalHolds::empty(),
        request: None,
    };
    assert_eq!(
        w.handler.find(&cx, &visitor("v")).await.unwrap_err(),
        PrivacyError::Forbidden
    );
}

#[tokio::test]
async fn the_entry_lists_every_table_and_the_clickhouse_store_with_the_analytics_retention() {
    use wrapt_privacy_api::Retention;
    let w = world(Vec::new(), None).await;
    let entry = privacy_entry(
        Arc::new(AbPrivacy::new(
            w.fx.deps.db.clone(),
            w.subjects.clone(),
            w.expander.clone(),
        )),
        365,
        90,
    );
    assert_eq!(entry.module, "ab");
    let mut stores: Vec<&str> = entry
        .categories
        .iter()
        .flat_map(|c| c.stores.iter().copied())
        .chain(entry.not_personal.iter().copied())
        .collect();
    stores.sort_unstable();
    assert!(stores.contains(&STORE), "{stores:?}");
    // Every table of the schema is listed exactly once.
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT 'experiments.' || table_name FROM information_schema.tables \
         WHERE table_schema = 'experiments' AND table_type = 'BASE TABLE' \
           AND table_name <> '_sqlx_migrations' ORDER BY 1",
    )
    .fetch_all(w.fx.test.admin())
    .await
    .unwrap();
    assert!(tables.len() >= 20, "{tables:?}");
    for table in &tables {
        assert_eq!(
            stores.iter().filter(|s| **s == table).count(),
            1,
            "{table} must be listed once"
        );
    }
    let rule = entry
        .retention
        .iter()
        .find(|r| r.key == "ab.exposures_first")
        .unwrap();
    assert_eq!(rule.default, Retention::Months(25));
}
