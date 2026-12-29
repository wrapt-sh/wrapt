//! Two transactions that change at the same time what plugins state about one contact: whichever
//! ends last, the copy of who may open it says what the Directory says (ADR-0126 section 9). And
//! what waits for whom. Needs `WRAPT_TEST_DATABASE_URL`. Fictional data only.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use uuid::Uuid;
use wrapt_db::Tx;
use wrapt_directory_api::{
    AssertionMethod, CreationPolicy, DirectoryWrites, EnsurePerson, IdentifierKind,
    OrganizationLink, RelationKind, RetractIdentifier,
};
use wrapt_projects_api::DEFAULT_PROJECT_ID;

use crate::entity_sources::{as_plugin, begin, email, open_through, works_at};
use crate::merge::{W, world};

const WEB: &str = "web-analytics";
const FIRST: &str = "wes@form.example";
const SECOND: &str = "wes@second.example";

fn writer(w: &W, plugin: &str) -> std::sync::Arc<dyn DirectoryWrites> {
    wrapt_app::modules::directory::writer_for(&w.t.app.platform, plugin)
}

/// Until `call` is over or waits for another transaction.
async fn over_or_waiting(w: &W, over: &AtomicBool) {
    for _ in 0..500 {
        let waiting = w
            .count(
                "SELECT count(*) FROM pg_stat_activity \
                 WHERE wait_event_type = 'Lock' AND datname = current_database()",
            )
            .await;
        if waiting > 0 || over.load(Ordering::SeqCst) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("neither over nor waiting");
}

/// The address `FIRST` of `person` gets another class.
async fn reclass(w: &W, tx: &mut Tx, person: Uuid) {
    let said = email(person, FIRST, Some("analytics.pii"));
    writer(w, WEB).assert_identifier(tx, &said).await.unwrap();
}

/// The address `SECOND` is withdrawn.
async fn withdraw(w: &W, tx: &mut Tx) {
    let end = RetractIdentifier {
        project_id: DEFAULT_PROJECT_ID,
        kind: IdentifierKind::Email,
        value: SECOND.to_owned(),
    };
    writer(w, WEB).retract_identifier(tx, &end).await.unwrap();
}

/// Web states two addresses of a person under the same class. One transaction gives the first
/// another class while a second one withdraws the other: alone, the withdrawal changes nobody's
/// rights. In both orders.
#[tokio::test]
async fn two_changes_at_once_leave_the_openers_of_both() {
    for reclass_first in [true, false] {
        let w = world().await;
        let wes = w.web_person(WEB, FIRST).await;
        as_plugin(&w, WEB, async |writer, tx| {
            let said = email(wes, SECOND, None);
            writer.assert_identifier(tx, &said).await.unwrap();
        })
        .await;
        open_through(&w, &[(wes, &["web-analytics/web/crm.pii"])]).await;

        let mut one = begin(&w, WEB).await;
        let mut two = begin(&w, WEB).await;
        if reclass_first {
            reclass(&w, &mut one, wes).await;
        } else {
            withdraw(&w, &mut one).await;
        }
        let over = AtomicBool::new(false);
        let second = async {
            if reclass_first {
                withdraw(&w, &mut two).await;
            } else {
                reclass(&w, &mut two, wes).await;
            }
            over.store(true, Ordering::SeqCst);
        };
        let first = async {
            over_or_waiting(&w, &over).await;
            one.commit().await.unwrap();
        };
        tokio::join!(second, first);
        two.commit().await.unwrap();
        open_through(&w, &[(wes, &["web-analytics/web/analytics.pii"])]).await;
    }
}

/// Many people of one organization arrive at once, each in a transaction of its own: each waits
/// for the ones before it, none fails, and nothing is lost.
#[tokio::test]
async fn arrivals_of_one_organization_do_not_block_each_other_for_good() {
    let w = world().await;
    let (_, works) = w.company("Known Works", "known.example").await;
    let arrive = async |n: usize| {
        let request = EnsurePerson {
            project: DEFAULT_PROJECT_ID,
            email: format!("p{n}@known.example"),
            display_name: Some(format!("Person {n}")),
            policy: CreationPolicy::Always,
            method: AssertionMethod::Form,
            organization: OrganizationLink::ByDomain,
        };
        let mut tx = begin(&w, WEB).await;
        let made = writer(&w, WEB).ensure_person(&mut tx, &request).await;
        let id = made.unwrap().person.unwrap().id;
        tx.commit().await.unwrap();
        id
    };
    let (a, b, c, d) = tokio::join!(arrive(1), arrive(2), arrive(3), arrive(4));
    let web: &[&str] = &["web-analytics/web/crm.pii"];
    open_through(
        &w,
        &[
            (works, &["crm/crm/", "web-analytics/web/crm.pii"]),
            (a, web),
            (b, web),
            (c, web),
            (d, web),
        ],
    )
    .await;
}

/// The CRM opens what it has as one source, whatever it states, so its statements change nobody's
/// rights: they do not wait for another transaction that links to the person or the company. Two
/// such transactions (one person added to two companies) would wait for each other.
#[tokio::test]
async fn what_the_crm_states_waits_for_no_link() {
    let w = world().await;
    let (_, ada) = w.person("Ada Example", "ada@known.example").await;
    let (_, works) = w.company("Known Works", "known.example").await;
    let mut link = w.t.test.admin().begin().await.unwrap();
    sqlx::query("SELECT id FROM graph.entity WHERE id = ANY($1) ORDER BY id FOR SHARE")
        .bind([ada, works])
        .execute(&mut *link)
        .await
        .unwrap();
    let mut tx = begin(&w, "crm").await;
    let states = async {
        let crm = writer(&w, "crm");
        let relation = [works_at(ada, works, None)];
        for relations in [&relation[..], &relation[..], &[]] {
            crm.sync_relations(&mut tx, ada, RelationKind::WorksAt, relations)
                .await
                .unwrap();
        }
    };
    tokio::time::timeout(Duration::from_secs(5), states)
        .await
        .expect("the CRM waits for the link");
    tx.commit().await.unwrap();
    link.rollback().await.unwrap();
    open_through(&w, &[(ada, &["crm/crm/"]), (works, &["crm/crm/"])]).await;
}

/// A merge holds both people and then needs the organization they work at; a plugin that states
/// something about that organization and one of them holds it and needs the person. The database
/// ends one of the two. When that is the merge, it runs again by itself.
#[tokio::test]
async fn a_merge_that_meets_a_statement_the_other_way_round_runs_again() {
    let w = world().await;
    let (_, works) = w.company("Known Works", "known.example").await;
    let ada = w.web_person(WEB, "ada@known.example").await;
    let bea = w.web_person(WEB, "bea@known.example").await;
    as_plugin(&w, WEB, async |writer, tx| {
        for person in [ada, bea] {
            let said = works_at(person, works, None);
            writer.assert_relation(tx, &said).await.unwrap();
        }
    })
    .await;
    let mut other = w.t.test.admin().begin().await.unwrap();
    let hold = "SELECT id FROM graph.entity WHERE id = $1 FOR NO KEY UPDATE";
    sqlx::query(hold)
        .bind(works)
        .execute(&mut *other)
        .await
        .unwrap();
    let over = AtomicBool::new(false);
    let merge = async {
        let merges = w.merges();
        let done = merges.merge_person(&w.admin, ada, bea).await;
        over.store(true, Ordering::SeqCst);
        done
    };
    let statement = async {
        // The merge waits first, so it is the one that finds out and ends.
        over_or_waiting(&w, &over).await;
        sqlx::query(hold)
            .bind(bea)
            .execute(&mut *other)
            .await
            .unwrap();
        other.commit().await.unwrap();
    };
    let (done, ()) = tokio::join!(merge, statement);
    done.unwrap();
    let web: &[&str] = &["web-analytics/web/crm.pii"];
    open_through(
        &w,
        &[
            (bea, web),
            (works, &["crm/crm/", "web-analytics/web/crm.pii"]),
        ],
    )
    .await;
}
