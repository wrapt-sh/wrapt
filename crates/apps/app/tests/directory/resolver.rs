//! The Directory resolver gives the CRM's answers (DR4 design D4): over the replay world, for
//! every Revenue hint and Campaigns email of the replay and for the system, an admin and a
//! member, the Directory's resolution mapped to the CRM's types equals the CRM's
//! `resolve_company` and `resolve_person(.., Never)`; keys, batches and the company listing equal
//! `company`, `person`, `company_names` and the company export. Needs `WRAPT_TEST_DATABASE_URL`.

use wrapt_app::modules::directory::resolve::{
    crm_company_resolution, crm_person_resolution, crm_project, lookup, resolver,
};
use wrapt_core::Ctx;
use wrapt_crm_api::{CreatePolicy, CrmError, ExportEntity};
use wrapt_directory_api::{DirectoryError, ProjectFilter};

use crate::caller_replay::{HINTS, KEYS, LEADS, RULE_HINTS, world};

fn show<T: std::fmt::Debug>(value: &T) -> String {
    format!("{value:?}")
}

/// The CRM's error and the Directory's, as one word each where they mean the same thing.
fn word_crm<T: std::fmt::Debug>(r: &Result<T, CrmError>) -> String {
    match r {
        Ok(v) => show(v),
        Err(CrmError::Invalid(_)) => "invalid".to_owned(),
        Err(e) => format!("error {e}"),
    }
}

fn word_dir<T: std::fmt::Debug>(r: &Result<T, DirectoryError>) -> String {
    match r {
        Ok(v) => show(v),
        Err(DirectoryError::Invalid(_)) => "invalid".to_owned(),
        Err(e) => format!("error {e}"),
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn resolver_equals_crm_resolver() {
    let w = world().await;
    let p = &w.t.app.platform;
    let dir = resolver(p);
    let crm = wrapt_app::modules::crm::service(p);
    let contexts: [(&str, &Ctx); 3] = [
        ("system", &w.system),
        ("admin", &w.admin),
        ("member", &w.member),
    ];
    let mut checked = 0;
    let mut found = 0;
    for (who, cx) in contexts {
        let project = crm_project(p, cx).await.unwrap();
        for hint in HINTS.iter().chain(&RULE_HINTS).chain(&LEADS) {
            let a = crm.resolve_company(cx, hint).await;
            let b = dir
                .resolve_organization(cx, project, hint)
                .await
                .map(crm_company_resolution);
            assert_eq!(word_crm(&a), word_dir(&b), "{who} organization {hint:?}");
            let a = crm
                .resolve_person(cx, hint, None, CreatePolicy::Never)
                .await;
            let b = dir
                .resolve_person(cx, project, hint)
                .await
                .map(crm_person_resolution);
            assert_eq!(word_crm(&a), word_dir(&b), "{who} person {hint:?}");
            checked += 2;
            found += usize::from(a.is_ok_and(|r| r.person.is_some()));
        }

        // By key (and the survivor of a merge, a trashed and a missing one).
        for key in KEYS {
            let a = crm
                .company(cx, key)
                .await
                .map(|c| (c.id.as_uuid(), c.key, c.name, c.redirected_from));
            let b = match lookup("C", key) {
                Some(which) => dir.organization_by(cx, which).await.map(|o| {
                    o.map(|k| {
                        let n = k.organization.row.number;
                        (
                            k.organization.row.id,
                            format!("C-{n}"),
                            k.organization.row.name,
                            k.redirected_from.map(|n| format!("C-{n}")),
                        )
                    })
                }),
                None => Ok(None),
            };
            match (a, b) {
                (Ok(a), Ok(Some(b))) => assert_eq!(a, b, "{who} company {key}"),
                (Err(CrmError::NotFound), Ok(None)) => {}
                (a, b) => panic!("{who} company {key}: crm {a:?}, directory {b:?}"),
            }
        }
        for key in ["P-1", "P-4", "P-5", "P-6", "P-7", "P-10", "P-99", "garbage"] {
            let a = crm
                .person(cx, key)
                .await
                .map(|x| (x.key, x.redirected_from));
            let b = match lookup("P", key) {
                Some(which) => dir.person_by(cx, which).await.map(|o| {
                    o.map(|k| {
                        (
                            format!("P-{}", k.person.row.number),
                            k.redirected_from.map(|n| format!("P-{n}")),
                        )
                    })
                }),
                None => Ok(None),
            };
            match (a, b) {
                (Ok(a), Ok(Some(b))) => assert_eq!(a, b, "{who} person {key}"),
                (Err(CrmError::NotFound), Ok(None)) => {}
                (a, b) => panic!("{who} person {key}: crm {a:?}, directory {b:?}"),
            }
        }

        // The batch.
        let keys: Vec<String> = KEYS.iter().map(|k| (*k).to_owned()).collect();
        let a = crm.company_names(cx, &keys).await.unwrap();
        let which: Vec<_> = KEYS.iter().filter_map(|k| lookup("C", k)).collect();
        let b = dir.organization_briefs(cx, &which).await.unwrap();
        let a: Vec<_> = a
            .into_iter()
            .map(|c| (c.id, c.key, c.name, c.redirected_from))
            .collect();
        let b: Vec<_> = b
            .into_iter()
            .map(|c| {
                (
                    c.id,
                    format!("C-{}", c.number),
                    c.name,
                    c.redirected_from.map(|n| format!("C-{n}")),
                )
            })
            .collect();
        assert_eq!(a, b, "{who} company_names");

        // The listing equals the company export's rows (key and name), paged.
        if who != "system" {
            let csv = crm.export(cx, ExportEntity::Companies).await.unwrap();
            let rows: Vec<(String, String)> = csv
                .lines()
                .skip(1)
                .filter_map(|l| {
                    let mut f = l.split(',');
                    Some((f.next()?.to_owned(), f.next()?.trim_matches('"').to_owned()))
                })
                .collect();
            let mut listed = Vec::new();
            let mut after = None;
            loop {
                let page = dir
                    .organization_page(cx, &ProjectFilter::Any, after, 3)
                    .await
                    .unwrap();
                let Some(last) = page.last() else { break };
                after = Some(last.row.number);
                listed.extend(
                    page.iter()
                        .map(|o| (format!("C-{}", o.row.number), o.row.name.clone())),
                );
            }
            assert_eq!(rows, listed, "{who} company export");
        }
    }
    assert!(
        checked > 100 && found > 5,
        "the inputs are meaningful: {checked}, {found}"
    );
}
