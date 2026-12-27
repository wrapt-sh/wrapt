//! The CRM in projects (ADR-0112, PJ6 T3 and T4): rows are born with their project, requests
//! resolve it the way the review answer B2 says, lookups and matching stay inside one project,
//! reads carry the project term and the explicit project filter, merges never cross projects, and
//! a new project gets its default pipeline. Needs `WRAPT_TEST_DATABASE_URL`.
//!
//! The same domain, email or slug in two projects is a PJ8 test (the old unique indexes stay until
//! then, ADR-0112 "Migration"): every value here is distinct across projects.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::ErrorCode;
use wrapt_core::principal::ModuleOff;
use wrapt_crm::project_testing;
use wrapt_crm_api::{CreatePolicy, CrmError, ExportEntity, MergeCompany, MergePerson};
use wrapt_projects_api::DEFAULT_PROJECT_ID;

use crate::support::{Fx, admin_all, cmd, member, member_in, pii_member};

/// Two registered projects with their default pipelines provisioned.
async fn world() -> (Fx, Uuid, Uuid) {
    let fx = Fx::new().await;
    let (a, b) = fx.two_projects().await;
    fx.project_created(a, "halcyon", "USD").await;
    fx.project_created(b, "meridian", "USD").await;
    fx.drain().await;
    (fx, a, b)
}

fn both(a: Uuid, b: Uuid) -> wrapt_core::principal::Principal {
    member_in(1, &[a, b])
}

async fn company_in(
    fx: &Fx,
    who: &wrapt_core::principal::Principal,
    project: &str,
    body: Value,
) -> String {
    let mut body = body;
    body["project"] = json!(project);
    fx.service
        .create_company(&fx.cx(who.clone()), cmd(body))
        .await
        .unwrap()
        .key
}

async fn person_in(
    fx: &Fx,
    who: &wrapt_core::principal::Principal,
    project: &str,
    body: Value,
) -> String {
    let mut body = body;
    body["project"] = json!(project);
    fx.service
        .create_person(&fx.cx(who.clone()), cmd(body))
        .await
        .unwrap()
        .key
}

async fn project_of(fx: &Fx, table: &'static str, number: i64) -> Option<Uuid> {
    let sql = match table {
        "company" => "SELECT project_id FROM crm.company WHERE number = $1",
        "person" => "SELECT project_id FROM crm.person WHERE number = $1",
        other => panic!("{other}"),
    };
    sqlx::query_scalar(sql)
        .bind(number)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn entity_project(fx: &Fx, key: &str) -> Option<Uuid> {
    let (prefix, number) = key.split_once('-').unwrap();
    sqlx::query_scalar("SELECT project_id FROM graph.entity WHERE prefix = $1 AND number = $2")
        .bind(prefix)
        .bind(number.parse::<i64>().unwrap())
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

// ----------------------------------------------------------------------------- stamping

#[tokio::test]
async fn with_isolation_off_every_insert_carries_the_default_project() {
    let fx = Fx::new().await;
    let cx = fx.cx(pii_member(1));
    fx.service
        .create_company(
            &cx,
            cmd(json!({"name": "Kestrel Robotics", "domains": ["kestrel.example"], "deal": {}})),
        )
        .await
        .unwrap();
    fx.service
        .create_person(
            &cx,
            cmd(json!({"full_name": "Rae Example", "emails": [{"email": "rae@kestrel.example"}]})),
        )
        .await
        .unwrap();
    for sql in [
        "SELECT project_id FROM crm.company",
        "SELECT project_id FROM crm.company_domain",
        "SELECT project_id FROM crm.person",
        "SELECT project_id FROM crm.person_email",
    ] {
        let rows: Vec<Option<Uuid>> = sqlx::query_scalar(sql)
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
        assert!(!rows.is_empty(), "{sql}");
        assert!(rows.iter().all(|p| *p == Some(DEFAULT_PROJECT_ID)), "{sql}");
    }
    for key in ["C-1", "P-1", "D-1"] {
        assert_eq!(
            entity_project(&fx, key).await,
            Some(DEFAULT_PROJECT_ID),
            "{key}"
        );
    }
    // The events carry the row's project.
    for kind in [
        "crm.company.created",
        "crm.person.created",
        "crm.deal.created",
    ] {
        let row = fx.events(kind).await.pop().unwrap();
        let acl: Value = sqlx::Row::get(&row, "acl");
        assert_eq!(acl["project_id"], json!(DEFAULT_PROJECT_ID), "{kind}");
    }
}

// ------------------------------------------------------------------------- provisioning

#[tokio::test]
async fn a_new_project_gets_its_default_pipeline_once_and_a_deal_can_be_created_there() {
    let (fx, a, b) = world().await;
    for project in [a, b] {
        let (pipelines, stages): (i64, i64) = (
            sqlx::query_scalar("SELECT count(*) FROM crm.pipeline WHERE project_id = $1")
                .bind(project)
                .fetch_one(fx.test.admin())
                .await
                .unwrap(),
            sqlx::query_scalar(
                "SELECT count(*) FROM crm.stage s JOIN crm.pipeline p ON p.id = s.pipeline_id \
                 WHERE p.project_id = $1",
            )
            .bind(project)
            .fetch_one(fx.test.admin())
            .await
            .unwrap(),
        );
        assert_eq!((pipelines, stages), (1, 6));
    }
    // A replayed event (a second one for the same project) changes nothing.
    fx.project_created(a, "halcyon", "USD").await;
    fx.drain().await;
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM crm.pipeline WHERE project_id = $1")
        .bind(a)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 1);
    // The Default project keeps the migrated pipeline; provisioning does not touch it.
    let slugs: Vec<String> = sqlx::query_scalar(
        "SELECT slug FROM crm.pipeline WHERE project_id IS NULL OR project_id = $1",
    )
    .bind(DEFAULT_PROJECT_ID)
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(slugs, ["sales"]);

    // A company with a deal in the new project: the deal is on the project's own pipeline.
    let who = both(a, b);
    let c = company_in(
        &fx,
        &who,
        "halcyon",
        json!({"name": "Alder Freight", "domains": ["alder.example"], "deal": {}}),
    )
    .await;
    assert_eq!(c, "C-1");
    let deal = fx.service.deal(&fx.cx(who.clone()), "D-1").await.unwrap();
    assert_eq!(deal.pipeline, "sales-halcyon");
    assert_eq!(entity_project(&fx, "D-1").await, Some(a));
    // The Default project's pipeline is not offered there.
    let err = fx
        .service
        .create_deal(&fx.cx(who), cmd(json!({"company": c, "pipeline": "sales"})))
        .await
        .unwrap_err();
    assert!(
        matches!(err, CrmError::Invalid(_)) || matches!(err, CrmError::Conflict { .. }),
        "{err:?}"
    );
}

// ------------------------------------------------------------------------- resolution

#[tokio::test]
async fn a_two_project_caller_names_the_project_of_a_create_and_keys_need_none() {
    let (fx, a, b) = world().await;
    let who = both(a, b);
    // No project: 422 project.required.
    let err = fx
        .service
        .create_company(&fx.cx(who.clone()), cmd(json!({"name": "Alder Freight"})))
        .await
        .unwrap_err();
    assert_eq!(err, CrmError::Project(ErrorCode::ProjectRequired));
    // Named by slug or id: stamped with it, the entity too.
    let c1 = company_in(
        &fx,
        &who,
        "halcyon",
        json!({"name": "Alder Freight", "domains": ["alder.example"]}),
    )
    .await;
    let c2 = company_in(
        &fx,
        &who,
        &b.to_string(),
        json!({"name": "Birch Rail", "domains": ["birch.example"]}),
    )
    .await;
    assert_eq!((c1.as_str(), c2.as_str()), ("C-1", "C-2"));
    assert_eq!(project_of(&fx, "company", 1).await, Some(a));
    assert_eq!(project_of(&fx, "company", 2).await, Some(b));
    assert_eq!(entity_project(&fx, "C-2").await, Some(b));
    let domain_projects: Vec<(String, Option<Uuid>)> =
        sqlx::query_as("SELECT domain, project_id FROM crm.company_domain ORDER BY domain")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(
        domain_projects,
        [
            ("alder.example".to_owned(), Some(a)),
            ("birch.example".to_owned(), Some(b))
        ]
    );
    // A key derives its project: a two-project caller and a workspace admin read either with no
    // `project`.
    for reader in [who.clone(), admin_all(9)] {
        for key in ["C-1", "C-2"] {
            assert_eq!(
                fx.service
                    .company(&fx.cx(reader.clone()), key)
                    .await
                    .unwrap()
                    .key,
                key
            );
        }
    }
    // A member of one project creates there without naming it.
    let only_a = member_in(2, &[a]);
    let c3 = fx
        .service
        .create_company(&fx.cx(only_a), cmd(json!({"name": "Cedar Tools"})))
        .await
        .unwrap();
    assert_eq!(project_of(&fx, "company", 3).await, Some(a));
    assert_eq!(c3.key, "C-3");
    // An unknown project and one the caller is not in answer the same 404.
    let outside = member_in(3, &[b]);
    let err = fx
        .service
        .create_company(
            &fx.cx(outside.clone()),
            cmd(json!({"name": "X", "project": "halcyon"})),
        )
        .await
        .unwrap_err();
    assert_eq!(err, CrmError::NotFound);
    let err = fx
        .service
        .create_company(
            &fx.cx(outside),
            cmd(json!({"name": "X", "project": "nowhere"})),
        )
        .await
        .unwrap_err();
    assert_eq!(err, CrmError::NotFound);
}

#[tokio::test]
async fn a_disabled_module_and_an_archived_project_refuse_a_create() {
    let (fx, a, b) = world().await;
    let off = member_in(1, &[a, b]).with_modules_off([ModuleOff {
        module: "crm".to_owned(),
        project: a,
    }]);
    let err = fx
        .service
        .create_company(
            &fx.cx(off.clone()),
            cmd(json!({"name": "Alder", "project": "halcyon"})),
        )
        .await
        .unwrap_err();
    assert_eq!(err, CrmError::Project(ErrorCode::ProjectModuleDisabled));
    // The other project is fine for the same caller.
    assert_eq!(
        company_in(&fx, &off, "meridian", json!({"name": "Birch"})).await,
        "C-1"
    );
    // An entity write in a project that is archived later is refused too (409 project.archived).
    fx.projects.archive(b);
    let err = fx
        .service
        .update_company(
            &fx.cx(both(a, b)),
            "C-1",
            cmd(json!({"name": "Renamed"})),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err, CrmError::Project(ErrorCode::ProjectArchived));
    let err = fx
        .service
        .create_person(
            &fx.cx(both(a, b)),
            cmd(json!({"full_name": "Rae", "project": "meridian"})),
        )
        .await
        .unwrap_err();
    assert_eq!(err, CrmError::Project(ErrorCode::ProjectArchived));
    let err = fx
        .service
        .create_company(
            &fx.cx(both(a, b)),
            cmd(json!({"name": "Late", "project": "meridian"})),
        )
        .await
        .unwrap_err();
    assert_eq!(err, CrmError::Project(ErrorCode::ProjectArchived));
}

// ----------------------------------------------------------------------------------- reads

#[tokio::test]
async fn reads_carry_the_project_term_and_the_requested_project_filter() {
    let (fx, a, b) = world().await;
    let who = both(a, b);
    company_in(
        &fx,
        &who,
        "halcyon",
        json!({"name": "Alder Freight", "domains": ["alder.example"], "deal": {}}),
    )
    .await;
    company_in(
        &fx,
        &who,
        "meridian",
        json!({"name": "Birch Rail", "domains": ["birch.example"], "deal": {}}),
    )
    .await;
    person_in(&fx, &who, "halcyon", json!({"full_name": "Rae Alder"})).await;
    person_in(&fx, &who, "meridian", json!({"full_name": "Sam Birch"})).await;
    // The events carry the row's project, so realtime and activity reach its members only (M5).
    let acls: Vec<Value> = fx
        .events("crm.company.created")
        .await
        .iter()
        .map(|r| sqlx::Row::get(r, "acl"))
        .collect();
    assert_eq!(
        acls.iter()
            .map(|a| a["project_id"].clone())
            .collect::<Vec<_>>(),
        [json!(a), json!(b)]
    );
    let deps = fx.deps.clone();
    let only_b = member_in(2, &[b]);
    let outsider = member_in(3, &[]);

    // The caller names a project: exactly its rows, whatever else the caller may read.
    let cx = fx.cx(who.clone());
    assert_eq!(
        project_testing::companies(deps.clone(), &cx, Some("halcyon"))
            .await
            .unwrap(),
        ["C-1"]
    );
    assert_eq!(
        project_testing::companies(deps.clone(), &cx, Some("meridian"))
            .await
            .unwrap(),
        ["C-2"]
    );
    assert_eq!(
        project_testing::deals(deps.clone(), &cx, Some("halcyon"))
            .await
            .unwrap(),
        ["D-1"]
    );
    assert_eq!(
        project_testing::deals(deps.clone(), &cx, Some("meridian"))
            .await
            .unwrap(),
        ["D-2"]
    );
    assert_eq!(
        project_testing::people(deps.clone(), &cx, Some("halcyon"))
            .await
            .unwrap(),
        ["P-1"]
    );
    // No project for a two-project caller: 422; `all` lists both.
    assert_eq!(
        project_testing::companies(deps.clone(), &cx, None)
            .await
            .unwrap_err(),
        (422, "project.required".to_owned())
    );
    let mut all = project_testing::companies(deps.clone(), &cx, Some("all"))
        .await
        .unwrap();
    all.sort();
    assert_eq!(all, ["C-1", "C-2"]);

    // A member of B only: sees B, never A, and A is the same 404 as an unknown project.
    let cx = fx.cx(only_b.clone());
    assert_eq!(
        project_testing::companies(deps.clone(), &cx, Some("all"))
            .await
            .unwrap(),
        ["C-2"]
    );
    assert_eq!(
        project_testing::companies(deps.clone(), &cx, None)
            .await
            .unwrap(),
        ["C-2"]
    );
    assert_eq!(
        project_testing::deals(deps.clone(), &cx, Some("all"))
            .await
            .unwrap(),
        ["D-2"]
    );
    assert_eq!(
        project_testing::people(deps.clone(), &cx, Some("all"))
            .await
            .unwrap(),
        ["P-2"]
    );
    assert_eq!(
        project_testing::companies(deps.clone(), &cx, Some("halcyon"))
            .await
            .unwrap_err()
            .0,
        404
    );
    assert_eq!(
        fx.service.company(&cx, "C-1").await.unwrap_err(),
        CrmError::NotFound
    );
    assert_eq!(
        fx.service.deal(&cx, "D-1").await.unwrap_err(),
        CrmError::NotFound
    );
    assert_eq!(
        fx.service.person(&cx, "P-1").await.unwrap_err(),
        CrmError::NotFound
    );
    assert_eq!(fx.service.company(&cx, "C-2").await.unwrap().key, "C-2");

    // A caller with no project reads nothing.
    let cx = fx.cx(outsider);
    assert!(
        project_testing::companies(deps.clone(), &cx, Some("all"))
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        project_testing::deals(deps.clone(), &cx, Some("all"))
            .await
            .unwrap()
            .is_empty()
    );

    // A workspace admin reads everything with `project=all` and one project by name.
    let cx = fx.cx(admin_all(9));
    let mut all = project_testing::companies(deps.clone(), &cx, Some("all"))
        .await
        .unwrap();
    all.sort();
    assert_eq!(all, ["C-1", "C-2"]);
    assert_eq!(
        project_testing::deals(deps.clone(), &cx, Some("halcyon"))
            .await
            .unwrap(),
        ["D-1"]
    );

    // The CSV export follows the same scope.
    let csv = project_testing::export(
        deps.clone(),
        &fx.cx(only_b),
        Some("all"),
        ExportEntity::Companies,
    )
    .await
    .unwrap();
    assert!(
        csv.contains("Birch Rail") && !csv.contains("Alder Freight"),
        "{csv}"
    );
    let csv = project_testing::export(
        deps,
        &fx.cx(admin_all(9)),
        Some("halcyon"),
        ExportEntity::Deals,
    )
    .await
    .unwrap();
    assert!(csv.contains("D-1") && !csv.contains("D-2"), "{csv}");
}

#[tokio::test]
async fn the_pipeline_routes_work_inside_the_resolved_project() {
    let (fx, a, b) = world().await;
    let cx_both = fx.cx(both(a, b));
    let cx_b = fx.cx(member_in(2, &[b]));
    // The service's trait reads a pipeline by slug in the caller's only project.
    assert_eq!(
        fx.service
            .pipeline(&cx_b, "sales-meridian")
            .await
            .unwrap()
            .slug,
        "sales-meridian"
    );
    assert_eq!(
        fx.service
            .pipeline(&cx_b, "sales-halcyon")
            .await
            .unwrap_err(),
        CrmError::NotFound
    );
    // A two-project caller must name the project for a slug.
    assert_eq!(
        fx.service
            .pipeline(&cx_both, "sales-meridian")
            .await
            .unwrap_err(),
        CrmError::Project(ErrorCode::ProjectRequired)
    );
    let listed = fx.service.pipelines(&cx_b).await.unwrap();
    assert_eq!(
        listed.iter().map(|p| p.slug.as_str()).collect::<Vec<_>>(),
        ["sales-meridian"]
    );
}

// ---------------------------------------------------------------- per-project lookups

#[tokio::test]
async fn domain_and_email_lookups_match_inside_one_project() {
    let (fx, a, b) = world().await;
    let who = both(a, b);
    let cx = fx.cx(pii_member(1).with_projects(wrapt_core::principal::ProjectSet::list([a, b])));
    company_in(
        &fx,
        &who,
        "halcyon",
        json!({"name": "Alder Freight", "domains": ["alder.example"]}),
    )
    .await;
    company_in(
        &fx,
        &who,
        "meridian",
        json!({"name": "Birch Rail", "domains": ["birch.example"]}),
    )
    .await;
    // The domain of A's company resolves in A and is unknown in B.
    let in_a = fx
        .service
        .resolve_company_in(&cx, "alder.example", Some(a))
        .await
        .unwrap();
    assert_eq!(in_a.company.unwrap().key, "C-1");
    let in_b = fx
        .service
        .resolve_company_in(&cx, "alder.example", Some(b))
        .await
        .unwrap();
    assert!(in_b.company.is_none());
    // A person created for B's company by the matching call lands in B, and A does not know them.
    let created = fx
        .service
        .resolve_person_in(
            &cx,
            "pat@birch.example",
            Some("Pat Birch"),
            CreatePolicy::IfCompanyKnown,
            Some(b),
        )
        .await
        .unwrap();
    assert!(created.created);
    let person = created.person.unwrap();
    assert_eq!(project_of(&fx, "person", 1).await, Some(b));
    let seen_in_a = fx
        .service
        .resolve_person_in(&cx, "pat@birch.example", None, CreatePolicy::Never, Some(a))
        .await
        .unwrap();
    assert!(seen_in_a.person.is_none());
    let seen_in_b = fx
        .service
        .resolve_person_in(&cx, "pat@birch.example", None, CreatePolicy::Never, Some(b))
        .await
        .unwrap();
    assert_eq!(seen_in_b.person.unwrap().key, person.key);
    // `ensure_person_in` finds the person only in their project.
    let ensured = fx
        .service
        .ensure_person_in(
            &cx,
            cmd(json!({"full_name": "Pat Birch", "email": "pat@birch.example"})),
            Some(b),
        )
        .await
        .unwrap();
    assert!(!ensured.created);
    // A person is a contact of a company of its own project only.
    let outcome = fx
        .service
        .add_contact(&cx, "C-1", cmd(json!({"person": person.key})))
        .await;
    assert!(outcome.is_err());
}

// ------------------------------------------------------------------------------- merge

#[tokio::test]
async fn a_merge_across_projects_is_refused_and_moves_nothing() {
    let (fx, a, b) = world().await;
    let who = both(a, b);
    let cx = fx.cx(admin_all(9).with_data_classes(pii_member(1).data_classes));
    company_in(
        &fx,
        &who,
        "halcyon",
        json!({"name": "Alder Freight", "domains": ["alder.example"], "deal": {}}),
    )
    .await;
    company_in(
        &fx,
        &who,
        "meridian",
        json!({"name": "Birch Rail", "domains": ["birch.example"], "deal": {}}),
    )
    .await;
    person_in(&fx, &who, "halcyon", json!({"full_name": "Rae Alder"})).await;
    person_in(&fx, &who, "meridian", json!({"full_name": "Sam Birch"})).await;

    let snapshot = |fx: &Fx| {
        let admin = fx.test.admin().clone();
        async move {
            let counts: Vec<i64> = vec![
                sqlx::query_scalar("SELECT count(*) FROM crm.company WHERE status = 'merged'")
                    .fetch_one(&admin)
                    .await
                    .unwrap(),
                sqlx::query_scalar("SELECT count(*) FROM crm.person WHERE status = 'merged'")
                    .fetch_one(&admin)
                    .await
                    .unwrap(),
                sqlx::query_scalar("SELECT count(*) FROM crm.company_domain")
                    .fetch_one(&admin)
                    .await
                    .unwrap(),
                sqlx::query_scalar("SELECT count(*) FROM crm.timeline_item")
                    .fetch_one(&admin)
                    .await
                    .unwrap(),
                sqlx::query_scalar("SELECT count(*) FROM crm.deal WHERE status = 'merged'")
                    .fetch_one(&admin)
                    .await
                    .unwrap(),
                sqlx::query_scalar("SELECT count(*) FROM crm.merge_record")
                    .fetch_one(&admin)
                    .await
                    .unwrap_or(0),
            ];
            let owners: Vec<(String, Uuid)> =
                sqlx::query_as("SELECT domain, company_id FROM crm.company_domain ORDER BY domain")
                    .fetch_all(&admin)
                    .await
                    .unwrap();
            (counts, owners)
        }
    };
    let before = snapshot(&fx).await;

    let is_cross =
        |e: &CrmError| matches!(e, CrmError::Invalid(v) if v[0].code == "crm.merge_cross_project");
    let c: MergeCompany = cmd(json!({"into": "C-2"}));
    let err = fx
        .service
        .merge_company(&cx, "C-1", c, None)
        .await
        .unwrap_err();
    assert!(is_cross(&err), "{err:?}");
    let err = fx
        .service
        .merge_preview_company(&cx, "C-1", "C-2")
        .await
        .unwrap_err();
    assert!(is_cross(&err), "{err:?}");
    let p: MergePerson = cmd(json!({"into": "P-2"}));
    let err = fx
        .service
        .merge_person(&cx, "P-1", p, None)
        .await
        .unwrap_err();
    assert!(is_cross(&err), "{err:?}");
    let err = fx
        .service
        .merge_preview_person(&cx, "P-1", "P-2")
        .await
        .unwrap_err();
    assert!(is_cross(&err), "{err:?}");
    assert_eq!(snapshot(&fx).await, before);
    // Two companies of the same project still merge.
    company_in(
        &fx,
        &who,
        "halcyon",
        json!({"name": "Alder Freight Ltd", "domains": ["alder-ltd.example"]}),
    )
    .await;
    fx.service
        .merge_company(&cx, "C-3", cmd(json!({"into": "C-1"})), None)
        .await
        .unwrap();
    assert_eq!(project_of(&fx, "company", 3).await, Some(a));
}

// -------------------------------------------------------------- the legacy, unscoped caller

#[tokio::test]
async fn an_unscoped_caller_works_in_the_default_project_without_naming_it() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let c = fx
        .service
        .create_company(
            &cx,
            cmd(json!({"name": "Kestrel Robotics", "domains": ["kestrel.example"], "deal": {}})),
        )
        .await
        .unwrap();
    assert_eq!(
        project_of(&fx, "company", 1).await,
        Some(DEFAULT_PROJECT_ID)
    );
    assert_eq!(fx.service.pipelines(&cx).await.unwrap().len(), 1);
    let found = fx
        .service
        .resolve_company_in(&cx, "kestrel.example", None)
        .await
        .unwrap();
    assert_eq!(found.company.unwrap().key, c.key);
    // Naming the Default project works too.
    let named = fx
        .service
        .create_company(
            &cx,
            cmd(json!({"name": "Heron Labs", "project": "default"})),
        )
        .await
        .unwrap();
    assert_eq!(named.key, "C-2");
    let all = project_testing::companies(fx.deps.clone(), &cx, None)
        .await
        .unwrap();
    assert_eq!(all.len(), 2);
}

// ------------------------------------------------------- review fixes (B1, B3, M8)

fn create_view(payload: Value) -> wrapt_shell_api::ProposalView {
    use wrapt_shell_api::{ProposalClass, ProposalId, ProposalState, ProposalView};
    let proposer = crate::support::agent(1, wrapt_core::actor::AgentKind::Thread, false).0;
    ProposalView {
        id: ProposalId::new(),
        key: "PC-1".parse().unwrap(),
        kind: "crm.create".into(),
        class: ProposalClass::EntityCreate,
        state: ProposalState::Pending,
        target: None,
        base_version: None,
        payload,
        edits: None,
        validated: None,
        applied: None,
        created_by: proposer.user_id(),
        proposer,
    }
}

fn create_handler(fx: &Fx) -> std::sync::Arc<dyn wrapt_shell_api::ApplyHandler> {
    wrapt_crm::apply_handlers(&fx.late)
        .into_iter()
        .find(|h| h.kind() == "crm.create")
        .unwrap()
}

/// B1: a generic `review.propose` payload is not trusted for its `project`: the proposing
/// principal's access and module switch decide, in validation and again in application.
#[tokio::test]
async fn a_generic_company_proposal_cannot_target_a_project_the_caller_cannot_write() {
    use wrapt_shell_api::{ApplyCall, Attempt};
    let (fx, a, b) = world().await;
    let h = create_handler(&fx);
    let confined = member_in(1, &[a]);
    let in_b = create_view(json!({
        "entity": "company",
        "company": {"name": "Smuggled", "project": b.to_string()},
    }));
    let cx = fx.cx(confined.clone());
    assert!(h.validate(&cx, &in_b, None).await.is_err());
    let applied = h
        .apply(
            &cx,
            &ApplyCall {
                view: &in_b,
                edits: None,
                attempt: Attempt(1),
            },
        )
        .await;
    assert!(applied.is_err());
    assert_eq!(fx.count("company").await, 0);

    // A project whose CRM module is switched off for the caller is refused the same way.
    let off = member_in(1, &[a, b]).with_modules_off([ModuleOff {
        module: "crm".to_owned(),
        project: b,
    }]);
    let cx = fx.cx(off);
    assert!(h.validate(&cx, &in_b, None).await.is_err());
    assert!(
        h.apply(
            &cx,
            &ApplyCall {
                view: &in_b,
                edits: None,
                attempt: Attempt(2),
            },
        )
        .await
        .is_err()
    );
    assert_eq!(fx.count("company").await, 0);

    // The caller's own project still works.
    let in_a = create_view(json!({
        "entity": "company",
        "company": {"name": "Honest", "project": a.to_string()},
    }));
    let cx = fx.cx(confined);
    h.validate(&cx, &in_a, None).await.unwrap();
    h.apply(
        &cx,
        &ApplyCall {
            view: &in_a,
            edits: None,
            attempt: Attempt(3),
        },
    )
    .await
    .unwrap();
    assert_eq!(project_of(&fx, "company", 1).await, Some(a));
}

/// B3: deleting or restoring a company inside an archived project is refused.
#[tokio::test]
async fn deleting_or_restoring_a_company_in_an_archived_project_is_refused() {
    let (fx, a, b) = world().await;
    let who = both(a, b);
    company_in(
        &fx,
        &who,
        "meridian",
        json!({"name": "Birch Rail", "deal": {}}),
    )
    .await;
    company_in(&fx, &who, "meridian", json!({"name": "Cedar Line"})).await;
    // One company is trashed while the project is live, the other is still live.
    fx.service
        .delete_company(&fx.cx(who.clone()), "C-2", None)
        .await
        .unwrap();
    fx.projects.archive(b);
    let archived = CrmError::Project(ErrorCode::ProjectArchived);
    assert_eq!(
        fx.service
            .delete_company(&fx.cx(who.clone()), "C-1", None)
            .await
            .unwrap_err(),
        archived
    );
    assert_eq!(
        fx.service
            .restore_company(&fx.cx(who.clone()), "C-2")
            .await
            .unwrap_err(),
        archived
    );
    let live: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM crm.company WHERE number = 1 AND deleted_at IS NULL",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(live, 1);
}

/// M8: the Default project's signal rules do not fire for a company of another project, and the
/// admin list and update work on the resolved project's rules only.
#[tokio::test]
async fn signal_rules_are_resolved_by_the_companys_project() {
    use wrapt_crm_api::{CompanyFact, SignalRuleKey};
    let (fx, a, b) = world().await;
    let who = both(a, b);
    let other = fx
        .service
        .create_company(
            &fx.cx(who.clone()),
            cmd(json!({"name": "Birch Rail", "project": "meridian"})),
        )
        .await
        .unwrap();
    let fact = |company: Uuid| -> CompanyFact {
        cmd(json!({
            "kind": "web_buying_signal", "fact_id": {"event_id": Uuid::now_v7()},
            "company": {"company": company},
            "detected_at": "2026-10-28T11:00:00Z", "pages": ["/pricing"], "people": 2,
            "views": 3, "period_days": 7, "source": "identified",
        }))
    };
    fx.clock.set("2026-10-28T12:00:00Z".parse().unwrap());
    let feed = wrapt_crm::signal_feed(fx.deps.clone());
    feed.apply(&fx.system_cx(), fact(other.id.as_uuid()))
        .await
        .unwrap();
    let signals: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM crm.timeline_item WHERE signal_rule_key IS NOT NULL",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(signals, 0, "Default's rules fired for another project");

    // A Default company still fires.
    let home = fx
        .service
        .create_company(
            &fx.cx(who.clone()),
            cmd(json!({"name": "Alder Freight", "project": "halcyon"})),
        )
        .await
        .unwrap();
    sqlx::query("UPDATE crm.company SET project_id = $1 WHERE id = $2")
        .bind(DEFAULT_PROJECT_ID)
        .bind(home.id.as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    feed.apply(&fx.system_cx(), fact(home.id.as_uuid()))
        .await
        .unwrap();
    let signals: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM crm.timeline_item WHERE signal_rule_key IS NOT NULL",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(signals, 1);

    // Admin list and update see the resolved project's rules: the seven of Default, none in a
    // project that has no copies (copying is PJ8).
    let admin = fx.cx(admin_all(9));
    let default = DEFAULT_PROJECT_ID.to_string();
    assert_eq!(
        project_testing::signal_rules(fx.deps.clone(), &admin, Some(&default))
            .await
            .unwrap()
            .len(),
        7
    );
    assert!(
        project_testing::signal_rules(fx.deps.clone(), &admin, Some("meridian"))
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        project_testing::disable_signal_rule(
            fx.deps.clone(),
            &admin,
            Some("meridian"),
            SignalRuleKey::WebBuyingSignal
        )
        .await
        .unwrap_err(),
        CrmError::NotFound
    );
}

// ------------------------------------------------- FU2: the destination a proposal declares

/// Projects FU2 (T2b): a company creation declares the project its payload names, resolved and
/// authorized like a direct create; a contact lands in its company's project; the other kinds
/// leave the choice to the shell.
#[tokio::test]
async fn a_company_and_a_contact_creation_declare_their_destination_project() {
    let (fx, a, b) = world().await;
    let h = create_handler(&fx);
    let who = both(a, b);
    let cx = fx.cx(who.clone());
    let named = create_view(json!({
        "entity": "company",
        "company": {"name": "Dest Freight", "project": b.to_string()},
    }));
    assert_eq!(h.destination_project(&cx, &named).await.unwrap(), Some(b));
    // two projects and none named: the same refusal a direct create gives
    let unnamed = create_view(json!({"entity": "company", "company": {"name": "Dest Freight"}}));
    assert!(h.destination_project(&cx, &unnamed).await.is_err());
    // a project the proposer cannot reach is refused
    let confined = fx.cx(member_in(1, &[a]));
    assert!(h.destination_project(&confined, &named).await.is_err());
    // a contact takes its company's project
    let company = company_in(&fx, &who, "meridian", json!({"name": "Dest Parent"})).await;
    let contact = create_view(json!({
        "entity": "contact",
        "company": company,
        "person": {"full_name": "Rae Example"},
    }));
    assert_eq!(h.destination_project(&cx, &contact).await.unwrap(), Some(b));
    // isolation off (an unscoped principal): the first project
    let off = fx.cx(member(1));
    assert_eq!(
        h.destination_project(&off, &unnamed).await.unwrap(),
        Some(DEFAULT_PROJECT_ID)
    );
}
