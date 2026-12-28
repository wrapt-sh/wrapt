//! Release R1's CRM write paths on a database in the shape R2 leaves behind (ADR-0126 section 15,
//! plan DR5a task 1): an operator who rolls back from R2 runs this release against `P`/`C`
//! prefixes owned by `directory`, graph rows whose module is `directory`, an `origin` of
//! `directory` on legacy rows and Directory rows with sources other than the CRM. Every write
//! the CRM makes (update, trash, restore, merge, erase, affiliation and domain changes) must
//! succeed for an entity R1 created before the flip, one it creates after the flip and the
//! adopted entity R2 created; erase also for the unadopted person. The expected rows are the
//! CRM's, the graph's and the Directory mirror's. The fixture is `fixtures/r2_shape.sql`.
//! Needs `WRAPT_TEST_DATABASE_URL`.

use serde_json::json;
use uuid::Uuid;
use wrapt_crm_api::{
    CompanyPatch, EraseMode, MergeCompany, MergePerson, PersonPatch, SubjectIdentifiers,
};

use crate::r2_world::{self, World, graph_row, id_of, scalar};

fn body<T: serde::de::DeserializeOwned>(v: serde_json::Value) -> T {
    serde_json::from_value(v).unwrap()
}

async fn count(w: &World, sql: &str, binds: &[Uuid], text: &[&str]) -> i64 {
    let mut q = sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()));
    for b in binds {
        q = q.bind(*b);
    }
    for s in text {
        q = q.bind((*s).to_owned());
    }
    q.fetch_one(w.t.test.admin()).await.unwrap()
}

/// Current Directory assertions of the CRM for an identifier value of an entity.
async fn crm_identifier(w: &World, entity: Uuid, kind: &str, value: &str) -> i64 {
    count(
        w,
        "SELECT count(*) FROM directory.identifier i \
         JOIN directory.identifier_assertion a ON a.identifier_id = i.id \
           AND a.valid_to IS NULL AND a.source_plugin = 'crm' \
         WHERE i.entity_id = $1 AND i.valid_to IS NULL AND i.kind = $2 AND i.value_norm = $3",
        &[entity],
        &[kind, value],
    )
    .await
}

/// Current Directory assertions of the CRM for the `works_at` relation of a pair.
async fn crm_works_at(w: &World, person: Uuid, company: Uuid) -> i64 {
    count(
        w,
        "SELECT count(*) FROM directory.relation r \
         JOIN directory.relation_assertion a ON a.relation_id = r.id \
           AND a.valid_to IS NULL AND a.source_plugin = 'crm' \
         WHERE r.kind = 'works_at' AND r.from_id = $1 AND r.to_id = $2 AND r.valid_to IS NULL",
        &[person, company],
        &[],
    )
    .await
}

/// The company paths: update, domain add and remove, trash, restore, and the affiliation of
/// `person` with it (change, end, restore).
async fn company_paths(w: &World, label: &str, co: &str, person: &str) {
    let id = id_of(&w.t, co).await;
    let pid = id_of(&w.t, person).await;

    let renamed = format!("{label} Renamed");
    let patch: CompanyPatch = body(json!({"name": renamed}));
    let c = w
        .crm
        .update_company(&w.system, co, patch, None)
        .await
        .unwrap_or_else(|e| panic!("{label}: update {co}: {e}"));
    assert_eq!(c.name, renamed, "{label}");
    assert_eq!(
        scalar::<String>(&w.t, "SELECT name FROM crm.company WHERE id = $1", id).await,
        renamed
    );
    assert_eq!(graph_row(&w.t, co).await.2, renamed, "{label}: graph title");
    assert_eq!(
        scalar::<String>(
            &w.t,
            "SELECT name FROM directory.organization WHERE id = $1",
            id
        )
        .await,
        renamed,
        "{label}: Directory mirror"
    );

    let domain = format!("{}-extra.example", label.to_lowercase());
    w.crm
        .add_domain(&w.system, co, body(json!({"domain": domain})), None)
        .await
        .unwrap_or_else(|e| panic!("{label}: add domain {co}: {e}"));
    assert_eq!(
        count(
            w,
            "SELECT count(*) FROM crm.company_domain WHERE company_id = $1 AND domain = $2",
            &[id],
            &[&domain]
        )
        .await,
        1
    );
    assert_eq!(
        crm_identifier(w, id, "domain", &domain).await,
        1,
        "{label}: mirrored domain"
    );
    w.crm
        .remove_domain(&w.system, co, &domain, None)
        .await
        .unwrap_or_else(|e| panic!("{label}: remove domain {co}: {e}"));
    assert_eq!(
        count(
            w,
            "SELECT count(*) FROM crm.company_domain WHERE company_id = $1 AND domain = $2",
            &[id],
            &[&domain]
        )
        .await,
        0
    );
    assert_eq!(
        crm_identifier(w, id, "domain", &domain).await,
        0,
        "{label}: domain retracted"
    );

    // Affiliation: change, end, restore.
    let contact = w
        .crm
        .update_contact(&w.system, co, person, body(json!({"title": "CTO"})))
        .await
        .unwrap_or_else(|e| panic!("{label}: update contact {co}/{person}: {e}"));
    assert_eq!(contact.title.as_deref(), Some("CTO"));
    assert_eq!(
        crm_works_at(w, pid, id).await,
        1,
        "{label}: relation asserted"
    );
    w.crm
        .remove_contact(&w.system, co, person)
        .await
        .unwrap_or_else(|e| panic!("{label}: remove contact {co}/{person}: {e}"));
    assert_eq!(
        count(w, "SELECT count(*) FROM crm.affiliation WHERE person_id = $1 AND company_id = $2 AND is_current", &[pid, id], &[]).await,
        0,
        "{label}: the affiliation ended"
    );
    assert_eq!(
        crm_works_at(w, pid, id).await,
        0,
        "{label}: relation retracted"
    );
    w.crm
        .add_contact(&w.system, co, body(json!({"person": person})))
        .await
        .unwrap_or_else(|e| panic!("{label}: add contact {co}/{person}: {e}"));
    assert_eq!(
        crm_works_at(w, pid, id).await,
        1,
        "{label}: relation asserted again"
    );

    // Trash and restore. An organization another plugin asserts too stays in the Directory while
    // it is in the CRM's trash; one only the CRM asserts goes with it.
    let kept = count(
        w,
        "SELECT count(*) FROM directory.organization WHERE id = $1 \
         AND array_remove(sources, 'crm') <> '{}'",
        &[id],
        &[],
    )
    .await
        == 1;
    assert_eq!(kept, label == "Adopted", "{label}: another source");
    let (graph, status) = if kept {
        ("active", "active")
    } else {
        ("deleted", "trashed")
    };
    w.crm
        .delete_company(&w.admin, co, None)
        .await
        .unwrap_or_else(|e| panic!("{label}: trash {co}: {e}"));
    assert!(
        scalar::<Option<wrapt_core::Timestamp>>(
            &w.t,
            "SELECT deleted_at FROM crm.company WHERE id = $1",
            id
        )
        .await
        .is_some(),
        "{label}: trashed"
    );
    assert_eq!(graph_row(&w.t, co).await.1, graph, "{label}: graph state");
    assert_eq!(
        scalar::<String>(
            &w.t,
            "SELECT status FROM directory.organization WHERE id = $1",
            id
        )
        .await,
        status,
        "{label}: Directory mirror"
    );
    w.crm
        .restore_company(&w.admin, co)
        .await
        .unwrap_or_else(|e| panic!("{label}: restore {co}: {e}"));
    assert!(
        scalar::<Option<wrapt_core::Timestamp>>(
            &w.t,
            "SELECT deleted_at FROM crm.company WHERE id = $1",
            id
        )
        .await
        .is_none(),
        "{label}: restored"
    );
    assert_eq!(
        graph_row(&w.t, co).await.1,
        "active",
        "{label}: graph state"
    );
    assert_eq!(
        scalar::<String>(
            &w.t,
            "SELECT status FROM directory.organization WHERE id = $1",
            id
        )
        .await,
        "active",
        "{label}: Directory mirror"
    );
}

#[tokio::test]
async fn r1_lifecycle_on_r2_shape_company_paths() {
    r2_world::run(|w| async move {
        let k = &w.keys;
        company_paths(&w, "Pre", &k.pre_co, &k.pre_p).await;
        company_paths(&w, "Post", &k.post_co, &k.post_p).await;
        company_paths(&w, "Adopted", &k.ad_co, &k.ad_p).await;
        // R1 stores no new module: rows keep the owner they had.
        assert_eq!(graph_row(&w.t, &k.post_co).await.0, "crm");
        assert_eq!(graph_row(&w.t, &k.ad_co).await.0, "directory");
    })
    .await;
}

async fn person_paths(w: &World, label: &str, person: &str) {
    let id = id_of(&w.t, person).await;
    let renamed = format!("{label} Person Renamed");
    let email = format!("{}-new@renamed.example", label.to_lowercase());
    let patch: PersonPatch = body(json!({
        "full_name": renamed, "emails": [{"email": email, "primary": true}]
    }));
    let p = w
        .crm
        .update_person(&w.system, person, patch, None)
        .await
        .unwrap_or_else(|e| panic!("{label}: update {person}: {e}"));
    assert_eq!(p.full_name.as_deref(), Some(renamed.as_str()));
    assert_eq!(
        scalar::<String>(&w.t, "SELECT full_name FROM crm.person WHERE id = $1", id).await,
        renamed
    );
    assert_eq!(
        count(
            w,
            "SELECT count(*) FROM crm.person_email WHERE person_id = $1",
            &[id],
            &[]
        )
        .await,
        1,
        "{label}: the emails were replaced"
    );
    assert_eq!(
        graph_row(&w.t, person).await.2,
        renamed,
        "{label}: graph title"
    );
    assert_eq!(
        scalar::<String>(
            &w.t,
            "SELECT display_name FROM directory.person WHERE id = $1",
            id
        )
        .await,
        renamed,
        "{label}: Directory mirror"
    );
    assert_eq!(
        crm_identifier(w, id, "email", &email).await,
        1,
        "{label}: new email mirrored"
    );
    assert_eq!(
        count(
            w,
            "SELECT count(*) FROM directory.identifier i \
             JOIN directory.identifier_assertion a ON a.identifier_id = i.id \
               AND a.valid_to IS NULL AND a.source_plugin = 'crm' \
             WHERE i.entity_id = $1 AND i.valid_to IS NULL AND i.kind = 'email'",
            &[id],
            &[],
        )
        .await,
        1,
        "{label}: the replaced emails are no longer asserted by the CRM"
    );
}

#[tokio::test]
async fn r1_lifecycle_on_r2_shape_person_paths() {
    r2_world::run(|w| async move {
        let k = &w.keys;
        person_paths(&w, "Pre", &k.pre_p).await;
        person_paths(&w, "Post", &k.post_p).await;
        person_paths(&w, "Adopted", &k.ad_p).await;
    })
    .await;
}

/// Merges `loser` into `survivor` (organizations) and checks the three stores.
async fn merge_company(w: &World, loser: &str, survivor: &str) {
    let (lid, sid) = (id_of(&w.t, loser).await, id_of(&w.t, survivor).await);
    let kept = w
        .crm
        .merge_company(
            &w.admin,
            loser,
            body::<MergeCompany>(json!({"into": survivor})),
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("merge {loser} into {survivor}: {e}"));
    assert_eq!(kept.key, survivor);
    assert_eq!(
        scalar::<String>(&w.t, "SELECT status FROM crm.company WHERE id = $1", lid).await,
        "merged"
    );
    assert_eq!(
        scalar::<Option<Uuid>>(
            &w.t,
            "SELECT merged_into_id FROM crm.company WHERE id = $1",
            lid
        )
        .await,
        Some(sid)
    );
    let g = graph_row(&w.t, loser).await;
    assert_eq!(
        (g.1.as_str(), g.3),
        ("merged", Some(sid)),
        "graph row of {loser}"
    );
    let d: (String, Option<Uuid>) =
        sqlx::query_as("SELECT status, merged_into FROM directory.organization WHERE id = $1")
            .bind(lid)
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(
        d,
        ("merged".to_owned(), Some(sid)),
        "Directory mirror of {loser}"
    );
}

async fn merge_person(w: &World, loser: &str, survivor: &str) {
    let (lid, sid) = (id_of(&w.t, loser).await, id_of(&w.t, survivor).await);
    let kept = w
        .crm
        .merge_person(
            &w.admin,
            loser,
            body::<MergePerson>(json!({"into": survivor})),
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("merge {loser} into {survivor}: {e}"));
    assert_eq!(kept.key, survivor);
    assert_eq!(
        scalar::<String>(&w.t, "SELECT status FROM crm.person WHERE id = $1", lid).await,
        "merged"
    );
    assert_eq!(
        scalar::<Option<Uuid>>(
            &w.t,
            "SELECT merged_into_id FROM crm.person WHERE id = $1",
            lid
        )
        .await,
        Some(sid)
    );
    let g = graph_row(&w.t, loser).await;
    assert_eq!(
        (g.1.as_str(), g.3),
        ("merged", Some(sid)),
        "graph row of {loser}"
    );
    let d: (String, Option<Uuid>) =
        sqlx::query_as("SELECT status, merged_into FROM directory.person WHERE id = $1")
            .bind(lid)
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(
        d,
        ("merged".to_owned(), Some(sid)),
        "Directory mirror of {loser}"
    );
}

#[tokio::test]
async fn r1_lifecycle_on_r2_shape_merges() {
    r2_world::run(|w| async move {
        let k = &w.keys;
        // An R1 entity merged into an R1 entity, into the adopted R2 entity; then the adopted
        // R2 entity is itself merged away into the pre-flip one.
        merge_company(&w, &k.pre_co2, &k.post_co).await;
        merge_company(&w, &k.post_co2, &k.ad_co).await;
        merge_company(&w, &k.ad_co, &k.pre_co).await;
        merge_person(&w, &k.pre_p2, &k.post_p).await;
        merge_person(&w, &k.post_p2, &k.ad_p).await;
        merge_person(&w, &k.ad_p, &k.pre_p).await;
        // The merged-away adopted entities answer with their survivor.
        assert_eq!(
            w.crm.company(&w.admin, &k.ad_co).await.unwrap().key,
            k.pre_co
        );
        assert_eq!(w.crm.person(&w.admin, &k.ad_p).await.unwrap().key, k.pre_p);
        // The stored module of no row changed.
        assert_eq!(graph_row(&w.t, &k.post_co).await.0, "crm");
        assert_eq!(graph_row(&w.t, &k.ad_co).await.0, "directory");
    })
    .await;
}

#[tokio::test]
async fn r1_lifecycle_on_r2_shape_erase() {
    r2_world::run(|w| async move {
        let k = &w.keys;
        let privacy = wrapt_app::modules::crm::privacy(&w.t.app.platform);
        // By reference for three people, by email for the unadopted one (it holds personal data
        // the installation keeps, so the CRM's erasure finds it).
        let by_ref = |key: &String| SubjectIdentifiers {
            emails: Vec::new(),
            person_refs: vec![key.clone()],
        };
        for key in [&k.pre_p, &k.post_p, &k.ad_p] {
            privacy
                .erase(&w.system, &by_ref(key), EraseMode::Delete)
                .await
                .unwrap_or_else(|e| panic!("erase {key}: {e}"));
        }
        privacy
            .erase(
                &w.system,
                &SubjectIdentifiers {
                    emails: vec!["una@unadopted.example".to_owned()],
                    person_refs: Vec::new(),
                },
                EraseMode::Delete,
            )
            .await
            .unwrap_or_else(|e| panic!("erase the unadopted person: {e}"));
        for key in [&k.pre_p, &k.post_p, &k.ad_p, &k.un_p] {
            let id = id_of(&w.t, key).await;
            assert_eq!(
                scalar::<String>(&w.t, "SELECT status FROM crm.person WHERE id = $1", id).await,
                "erased",
                "{key}: CRM row"
            );
            assert!(
                scalar::<Option<String>>(
                    &w.t,
                    "SELECT full_name FROM crm.person WHERE id = $1",
                    id
                )
                .await
                .is_none(),
                "{key}: name removed"
            );
            assert_eq!(
                count(
                    &w,
                    "SELECT count(*) FROM crm.person_email WHERE person_id = $1",
                    &[id],
                    &[]
                )
                .await,
                0,
                "{key}: emails removed"
            );
            assert_eq!(graph_row(&w.t, key).await.1, "erased", "{key}: graph state");
            assert_eq!(
                scalar::<String>(
                    &w.t,
                    "SELECT status FROM directory.person WHERE id = $1",
                    id
                )
                .await,
                "erased",
                "{key}: Directory mirror"
            );
            assert!(
                scalar::<Option<String>>(
                    &w.t,
                    "SELECT display_name FROM directory.person WHERE id = $1",
                    id
                )
                .await
                .is_none(),
                "{key}: Directory name removed"
            );
            assert_eq!(
                count(
                    &w,
                    "SELECT count(*) FROM directory.identifier WHERE entity_id = $1",
                    &[id],
                    &[]
                )
                .await,
                0,
                "{key}: Directory identifiers removed"
            );
        }
    })
    .await;
}
