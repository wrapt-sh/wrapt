//! The replay harness of DR4 (plan DR4 task 1, design D3): recorded fictional inputs of every
//! caller that moves to the Directory (Revenue customer hints, meeting participant lists, campaign
//! lead emails, mail sources, Analytics export pages, domain rules) run through the CRM-backed and
//! the Directory-backed read path of the seam (`wrapt_app::modules::directory::seam`), with every
//! plugin enabled, and the outputs must be equal. Each caller's builder replaces the Directory stub
//! of its seam factory; until then every `replay_*` test fails.
//!
//! Later builders reuse the fixture: `let w = crate::caller_replay::world().await;` gives the app with
//! the CRM back-filled and a full drift run clean (the Directory serves), the people and
//! organizations listed in [`world`], and the contexts `w.admin` (Maya, admin), `w.member` (Tom,
//! cannot read the restricted records `C-7` and `P-6`) and `w.system`. Needs
//! `WRAPT_TEST_DATABASE_URL`.

use serde_json::json;
use wrapt_app::modules::directory::seam::{
    BaseTable, ParticipantInput, ReadPath, analytics_base_rows, analytics_base_rows_since,
    campaigns_people_by_email, mail_sources, meetings_match, revenue_companies,
};
use wrapt_core::principal::{DataClass, DataClassSet, Principal, PrincipalKind, Role};
use wrapt_core::time::Clock;
use wrapt_core::{Actor, Ctx};
use wrapt_crm_api::{
    CompanyPatch, CompanyStatus, CreateCompany, CreatePerson, EraseMode, MergeCompany, MergePerson,
    SetMatchOverride, SubjectIdentifiers,
};
use wrapt_directory::DriftMode;
use wrapt_outreach_api::{SourceKind, SourceRef};

use crate::support::{self, MAYA, TOM, TestApp};

/// `(label, debug text of the answer)` pairs, in a fixed order.
type Outputs = Vec<(String, String)>;

/// The replay fixture: the app, the contexts and the keys of the interesting records.
#[allow(dead_code)]
pub struct World {
    pub t: TestApp,
    pub system: Ctx,
    /// Maya, an admin: reads everything, including the restricted records.
    pub admin: Ctx,
    /// Tom, a member: cannot read `C-7` and `P-6`.
    pub member: Ctx,
}

impl World {
    fn readers(&self) -> [(&'static str, &Ctx); 2] {
        [("admin", &self.admin), ("member", &self.member)]
    }
}

/// A fresh session context with the given data classes.
fn session(t: &TestApp, user: wrapt_core::id::UserId, role: Role, classes: DataClassSet) -> Ctx {
    let clock: std::sync::Arc<dyn Clock> = t.clock.clone();
    let principal = Principal::new(user, role, PrincipalKind::Session)
        .with_auth_time(clock.now())
        .with_data_classes(classes);
    Ctx::builder(Actor::User { user_id: user }, principal, clock)
        .build()
        .unwrap()
}

fn body<T: serde::de::DeserializeOwned>(v: serde_json::Value) -> T {
    serde_json::from_value(v).unwrap()
}

/// The fixture. Organizations (all through the CRM service, so the Directory is dual-written):
/// `C-1` Kestrel Robotics (`kestrel.example`, `kestrel-labs.example`), `C-2` Lumen Works
/// (`lumen.example`), `C-3` hidden, `C-4` trashed, `C-5` survivor of the merge of `C-6`, `C-7`
/// restricted to Maya, `C-8` Lumen Works Europe. People: `P-1` Ada (C-1), `P-2` Bo (C-2), `P-3`
/// Carol (C-2), `P-4` Dan (C-1, trashed), `P-5` Eve (C-2, erased), `P-6` Fay (C-7, restricted),
/// `P-7` Gus (no organization), `P-8` Ivy (`ivy@gmail.com`), `P-9` Hank (survivor), `P-10` merged
/// into `P-9`. Accounts `quince:ws-1` (C-1), `quince:ws-2` (C-2), `quince:ws-3` (unlinked), `quince:ws-4`
/// (unlinked by hand). Match overrides: the email `override-me@lumen.example` to `C-1`, the domain
/// `moved.example` to `C-2`, the email `noreply@kestrel.example` to nobody. `newco.example` is an
/// ignored suggestion. The CRM's seeded free-mail, disposable and ignored rules are there, and
/// `wrapt.example` is the workspace (internal) domain of the development configuration.
/// Afterwards the CRM back-fill ran and a full drift run found nothing.
///
/// Not covered: nothing the CRM API or SQL can set is missing.
#[allow(clippy::too_many_lines)]
pub async fn world() -> World {
    let t = support::app_with(Vec::new()).await;
    support::sync_jobs(&t).await;
    support::load_fixture_people(&t).await;
    let system = Ctx::system("replay", t.app.platform.clock.clone());
    t.app
        .platform
        .graph
        .sync_registry(t.test.db(), &system)
        .await
        .unwrap();
    // Maya reads every data class; Tom reads people's contact data (so an email lookup is not
    // refused for lack of it) but not the restricted records.
    let admin = session(&t, MAYA, Role::Admin, DataClassSet::ALL);
    let member = session(
        &t,
        TOM,
        Role::Member,
        DataClassSet::from_iter([DataClass::CrmPii]),
    );
    let crm = wrapt_app::modules::crm::service(&t.app.platform);

    let companies = [
        (
            "Kestrel Robotics",
            "kestrel.example",
            &["kestrel-labs.example"][..],
        ),
        ("Lumen Works", "lumen.example", &[]),
        ("Hidden Holdings", "hidden.example", &[]),
        ("Trashed Tools", "trashed.example", &[]),
        ("Survivor Co", "survivor.example", &[]),
        ("Loser Co", "loser.example", &[]),
        ("Restricted Org", "restricted.example", &[]),
        ("Lumen Works Europe", "lumen-eu.example", &[]),
    ];
    for (name, website, domains) in companies {
        let c: CreateCompany = body(json!({"name": name, "website": website, "domains": domains}));
        crm.create_company(&system, c).await.unwrap();
    }
    // (company, name, email); `None` company: the person has no organization.
    let people = [
        (Some("C-1"), "Ada Example", "ada@kestrel.example"),
        (Some("C-2"), "Bo Example", "bo@lumen.example"),
        (Some("C-2"), "Carol Example", "carol.example@lumen.example"),
        (Some("C-1"), "Dan Example", "dan@kestrel.example"),
        (Some("C-2"), "Eve Example", "eve@lumen.example"),
        (Some("C-7"), "Fay Example", "fay@restricted.example"),
        (None, "Gus Example", "gus@independent.example"),
        (None, "Ivy Example", "ivy@gmail.com"),
        (Some("C-2"), "Hank Example", "hank@lumen.example"),
        (Some("C-2"), "Hank Old Example", "hank-old@lumen.example"),
    ];
    for (company, name, email) in people {
        let person = json!({"full_name": name, "emails": [{"email": email}]});
        match company {
            Some(c) => {
                crm.add_contact(&system, c, body(json!({ "person": person })))
                    .await
                    .unwrap();
            }
            None => {
                let p: CreatePerson = body(person);
                crm.create_person(&system, p).await.unwrap();
            }
        }
    }

    // Product accounts as the previous binary left them, then links by hand.
    for n in 1..=4 {
        sqlx::query(
            "INSERT INTO crm.product_account (namespace, account_id, name) VALUES ('quince', $1, $2)",
        )
        .bind(format!("ws-{n}"))
        .bind(format!("Workspace {n}"))
        .execute(t.test.admin())
        .await
        .unwrap();
    }
    for (company, account) in [("C-1", "ws-1"), ("C-2", "ws-2"), ("C-1", "ws-4")] {
        crm.link_account(
            &admin,
            company,
            body(json!({"account_ref": format!("quince:{account}")})),
        )
        .await
        .unwrap();
    }
    crm.unlink_account(&admin, "C-1", "quince:ws-4")
        .await
        .unwrap();

    // States: hidden, trashed, merged, restricted, erased.
    let hide = CompanyPatch {
        status: Some(CompanyStatus::Hidden),
        ..CompanyPatch::default()
    };
    crm.update_company(&admin, "C-3", hide, None).await.unwrap();
    crm.delete_company(&admin, "C-4", None).await.unwrap();
    let merge: MergeCompany = body(json!({"into": "C-5"}));
    crm.merge_company(&admin, "C-6", merge, None).await.unwrap();
    let merge: MergePerson = body(json!({"into": "P-9"}));
    crm.merge_person(&admin, "P-10", merge, None).await.unwrap();
    sqlx::query(
        "UPDATE crm.company SET visibility = 'restricted', acl_principals = ARRAY[$1::uuid] \
         WHERE number = 7",
    )
    .bind(MAYA.as_uuid())
    .execute(t.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "UPDATE crm.person SET visibility = 'restricted', acl_principals = ARRAY[$1::uuid] \
         WHERE number = 6",
    )
    .bind(MAYA.as_uuid())
    .execute(t.test.admin())
    .await
    .unwrap();
    sqlx::query("UPDATE crm.person SET deleted_at = now() WHERE number = 4")
        .execute(t.test.admin())
        .await
        .unwrap();
    wrapt_app::modules::crm::privacy(&t.app.platform)
        .erase(
            &system,
            &SubjectIdentifiers {
                emails: Vec::new(),
                person_refs: vec!["P-5".to_owned()],
            },
            EraseMode::Delete,
        )
        .await
        .unwrap();

    // Match overrides and the ignored suggestion.
    for (kind, key, target) in [
        ("email", "override-me@lumen.example", Some("C-1")),
        ("domain", "moved.example", Some("C-2")),
        ("email", "noreply@kestrel.example", None),
    ] {
        let o: SetMatchOverride =
            body(json!({"subject_kind": kind, "subject_key": key, "target": target}));
        crm.set_override(&admin, o).await.unwrap();
    }
    let suggest = ParticipantInput {
        meeting_ref: "M-900".to_owned(),
        owner_id: MAYA,
        participants: vec![wrapt_crm_api::Participant {
            email: "visitor@newco.example".to_owned(),
            display_name: None,
        }],
        flags: wrapt_crm_api::MatchFlags::default(),
    };
    crm.match_participants(&admin, suggest).await.unwrap();
    crm.ignore_suggestion(&admin, "newco.example")
        .await
        .unwrap();

    // The previous binary wrote it all: copy it again from the CRM, then check for drift.
    sqlx::query(
        "TRUNCATE directory.person, directory.organization, directory.account, \
         directory.identifier, directory.identifier_assertion, directory.relation, \
         directory.relation_assertion, directory.attribute, directory.merge_record, \
         directory.decision, directory.domain_rule, directory.match_override CASCADE",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
    let job = wrapt_app::modules::crm::directory_backfill(&t.app.platform);
    assert!(job.run(&system, 7, || false).await.unwrap().done);
    let drift = wrapt_app::modules::directory::drift_checker(&t.app.platform);
    assert_eq!(
        drift.check(&system, DriftMode::Full).await.unwrap().drift,
        0
    );
    let gate = wrapt_app::modules::directory::gate(&t.app.platform);
    assert!(gate.serves(&system).await, "the Directory serves");
    World {
        t,
        system,
        admin,
        member,
    }
}

fn show<T: std::fmt::Debug>(answer: &T) -> String {
    format!("{answer:?}")
}

/// Compares the two paths label by label and reports every difference.
fn assert_same(caller: &str, crm: &Outputs, directory: &Outputs) {
    assert_eq!(crm.len(), directory.len(), "{caller}: the same inputs ran");
    let diffs: Vec<String> = crm
        .iter()
        .zip(directory)
        .filter(|(a, b)| a != b)
        .map(|((label, a), (_, b))| format!("  {label}\n    crm:       {a}\n    directory: {b}"))
        .collect();
    assert!(
        diffs.is_empty(),
        "{caller}: {} of {} answers differ\n{}",
        diffs.len(),
        crm.len(),
        diffs.join("\n")
    );
}

/// The CRM path's answer for `label` contains `needle` (so the harness itself is meaningful).
fn expect(out: &Outputs, label: &str, needle: &str) {
    let (_, answer) = out
        .iter()
        .find(|(l, _)| l == label)
        .unwrap_or_else(|| panic!("no input {label}"));
    assert!(answer.contains(needle), "{label}: {answer} lacks {needle}");
}

// ---------------------------------------------------------------------------------------- Revenue

pub const HINTS: [&str; 17] = [
    "kestrel.example",
    "kestrel-labs.example",
    "ada@kestrel.example",
    "ADA@Kestrel.Example",
    "lumen.example",
    "hidden.example",
    "trashed.example",
    "survivor.example",
    "loser.example",
    "restricted.example",
    "fay@restricted.example",
    "unknown-biz.example",
    "someone@gmail.com",
    "wrapt.example",
    "eve@lumen.example",
    "not an address",
    "",
];
pub const KEYS: [&str; 8] = ["C-1", "C-2", "C-3", "C-4", "C-6", "C-7", "C-99", "garbage"];
const NAMES: [&str; 6] = [
    "Kestrel Robotics",
    "kestrel robotics inc",
    "Lumen Works",
    "Lu",
    "Restricted Org",
    "nothing like it",
];

async fn revenue_outputs(w: &World, path: ReadPath) -> Outputs {
    let companies = revenue_companies(&w.t.app.platform, path);
    let mut out = Outputs::new();
    for (who, cx) in w.readers() {
        for hint in HINTS {
            let a = companies.resolve(cx, hint).await;
            out.push((format!("{who} resolve {hint:?}"), show(&a)));
        }
        for key in KEYS {
            let a = companies.by_key(cx, key).await;
            out.push((format!("{who} by_key {key}"), show(&a)));
        }
        let keys: Vec<String> = KEYS.iter().map(|k| (*k).to_owned()).collect();
        out.push((
            format!("{who} by_keys"),
            show(&companies.by_keys(cx, &keys).await),
        ));
        for name in NAMES {
            let a = companies.search(cx, name).await;
            out.push((format!("{who} search {name:?}"), show(&a)));
        }
    }
    out
}

#[tokio::test]
async fn replay_revenue() {
    let w = world().await;
    let crm = revenue_outputs(&w, ReadPath::Crm).await;
    expect(&crm, "admin resolve \"kestrel.example\"", "DomainExact");
    expect(&crm, "admin resolve \"ada@kestrel.example\"", "DomainExact");
    expect(&crm, "admin resolve \"someone@gmail.com\"", "FreeMail");
    expect(&crm, "admin by_key C-6", "C-5");
    expect(&crm, "admin search \"Lu\"", "[]");
    expect(&crm, "member by_key C-7", "None");
    let directory = revenue_outputs(&w, ReadPath::Directory).await;
    assert_same("revenue", &crm, &directory);
}

/// The account links: after Revenue consumed the CRM's link events, its projection
/// (`revenue.account_company`) and the Directory's `billed_as` relations name the same company
/// for every account of the fixture (`quince:ws-1` C-1, `quince:ws-2` C-2, `quince:ws-3` never linked,
/// `quince:ws-4` linked and unlinked), and the CRM path says "use the projection".
#[tokio::test]
async fn replay_revenue_accounts() {
    use wrapt_revenue::AccountCompany;
    let w = world().await;
    let p = &w.t.app.platform;
    // Revenue's consumers read the events the CRM emitted while the fixture was built.
    for _ in 0..3 {
        let _ = wrapt_testkit::events::drain(&p.events, w.t.test.db())
            .await
            .unwrap();
    }
    let directory = revenue_companies(p, ReadPath::Directory);
    let crm = revenue_companies(p, ReadPath::Crm);
    let mut linked = 0;
    for n in 1..=4 {
        let account = format!("quince:ws-{n}");
        let projection: Option<(uuid::Uuid, String)> = sqlx::query_as(
            "SELECT company_id, company_key FROM revenue.account_company WHERE account_ref = $1",
        )
        .bind(&account)
        .fetch_optional(w.t.test.admin())
        .await
        .unwrap();
        linked += usize::from(projection.is_some());
        let answer = match directory.account_company(&w.system, &account).await {
            Ok(AccountCompany::Linked(c)) => c.map(|c| (c.id, c.key)),
            other => panic!("{account}: {other:?}"),
        };
        assert_eq!(answer, projection, "{account}");
        assert_eq!(
            crm.account_company(&w.system, &account).await,
            Ok(AccountCompany::Projection),
            "{account}: the CRM path keeps the projection"
        );
    }
    assert_eq!(linked, 2, "the projection holds ws-1 and ws-2");
}

/// The asked row of a merged key is authorized as well as the survivor (the CRM checks both): with
/// the merged `C-6` restricted to Maya, or in a data class the member lacks, both paths answer the
/// same for the member and the admin, by key, by keys and by search of the survivor's name.
#[tokio::test]
async fn replay_revenue_merged_loser_unreadable() {
    let w = world().await;
    for (label, set) in [
        (
            "restricted",
            "visibility = 'restricted', acl_principals = ARRAY['{maya}'::uuid]",
        ),
        ("data class", "data_class = 'revenue'"),
    ] {
        let set = set.replace("{maya}", &MAYA.as_uuid().to_string());
        for table in ["crm.company", "directory.organization"] {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE {table} SET {set} WHERE number = 6"
            )))
            .execute(w.t.test.admin())
            .await
            .unwrap();
        }
        let crm = revenue_outputs(&w, ReadPath::Crm).await;
        let directory = revenue_outputs(&w, ReadPath::Directory).await;
        assert_same(&format!("revenue (loser {label})"), &crm, &directory);
        sqlx::query(
            "UPDATE crm.company SET visibility = 'org', acl_principals = '{}', data_class = NULL \
             WHERE number = 6",
        )
        .execute(w.t.test.admin())
        .await
        .unwrap();
        sqlx::query(
            "UPDATE directory.organization SET visibility = 'org', acl_principals = '{}', \
             data_class = NULL WHERE number = 6",
        )
        .execute(w.t.test.admin())
        .await
        .unwrap();
    }
}

/// With project isolation on, a member of exactly one project (the Default one) and a member of
/// two get the CRM's answers on the Directory path, for every input (the name search included, whose
/// project scope is the CRM export's: one project, or `project_required` for several).
#[tokio::test]
async fn replay_revenue_scoped_members() {
    use wrapt_core::principal::ProjectSet;
    let w = world().await;
    let default = wrapt_projects_api::DEFAULT_PROJECT_ID;
    let other = uuid::Uuid::now_v7();
    let scoped = |projects: Vec<uuid::Uuid>| {
        let cx = session(
            &w.t,
            TOM,
            Role::Member,
            DataClassSet::from_iter([DataClass::CrmPii]),
        );
        let principal = cx
            .principal()
            .clone()
            .with_projects(ProjectSet::List(projects));
        let clock: std::sync::Arc<dyn Clock> = w.t.clock.clone();
        Ctx::builder(Actor::User { user_id: TOM }, principal, clock)
            .build()
            .unwrap()
    };
    let one = scoped(vec![default]);
    let two = scoped(vec![default, other]);
    let readers: [(&'static str, &Ctx); 2] = [("one project", &one), ("two projects", &two)];
    let outputs = |path: ReadPath| {
        let w = &w;
        async move {
            let mut out = Outputs::new();
            for (who, cx) in readers {
                // One adapter per reader: the names cache is shared by callers.
                let companies = revenue_companies(&w.t.app.platform, path);
                for hint in HINTS {
                    out.push((
                        format!("{who} resolve {hint:?}"),
                        show(&companies.resolve(cx, hint).await),
                    ));
                }
                for key in KEYS {
                    out.push((
                        format!("{who} by_key {key}"),
                        show(&companies.by_key(cx, key).await),
                    ));
                }
                for name in NAMES {
                    out.push((
                        format!("{who} search {name:?}"),
                        show(&companies.search(cx, name).await),
                    ));
                }
            }
            out
        }
    };
    let crm = outputs(ReadPath::Crm).await;
    expect(&crm, "one project search \"Lumen Works\"", "Lumen Works");
    expect(&crm, "two projects search \"Lumen Works\"", "Err");
    let directory = outputs(ReadPath::Directory).await;
    assert_same("revenue (scoped members)", &crm, &directory);
}

// -------------------------------------------------------------------------------------- Campaigns

pub const LEADS: [&str; 14] = [
    "ada@kestrel.example",
    "Ada@KESTREL.example",
    "bo@lumen.example",
    "Carol.Example@LUMEN.example",
    "carol.example+event@lumen.example",
    "nobody@kestrel.example",
    "eve@lumen.example",
    "dan@kestrel.example",
    "fay@restricted.example",
    "ivy@gmail.com",
    "hank@lumen.example",
    "hank-old@lumen.example",
    "not-an-email",
    "",
];

async fn campaigns_outputs(w: &World, path: ReadPath, extra: &[&str]) -> Outputs {
    let people = campaigns_people_by_email(&w.t.app.platform, path);
    let mut out = Outputs::new();
    for (who, cx) in w.readers() {
        for email in LEADS.iter().chain(extra) {
            let a = people.find_in(cx, email, None).await;
            out.push((format!("{who} find {email:?}"), show(&a)));
        }
    }
    out
}

#[tokio::test]
async fn replay_campaigns() {
    let w = world().await;
    let crm = campaigns_outputs(&w, ReadPath::Crm, &[]).await;
    expect(&crm, "admin find \"ada@kestrel.example\"", "Found");
    expect(
        &crm,
        "admin find \"carol.example+event@lumen.example\"",
        "NotFound",
    );
    expect(&crm, "admin find \"eve@lumen.example\"", "Erased");
    expect(&crm, "admin find \"not-an-email\"", "Invalid");
    let directory = campaigns_outputs(&w, ReadPath::Directory, &[]).await;
    assert_same("campaigns", &crm, &directory);
}

// ------------------------------------------------------------------------------------------ Mail

async fn mail_outputs(w: &World, path: ReadPath) -> Outputs {
    let sources = mail_sources(&w.t.app.platform, path);
    let mut out = Outputs::new();
    let refs = [
        (
            SourceKind::CrmPerson,
            ["P-1", "P-4", "P-5", "P-6", "P-7", "P-10", "P-99", "garbage"],
        ),
        (
            SourceKind::CrmCompany,
            ["C-1", "C-3", "C-4", "C-6", "C-7", "C-99", "garbage", "C-2"],
        ),
    ];
    for (who, cx) in w.readers() {
        for (kind, keys) in &refs {
            for key in keys {
                let source = SourceRef {
                    kind: *kind,
                    reference: (*key).to_owned(),
                };
                let a = sources.check(cx, &source).await;
                out.push((format!("{who} {kind:?} {key}"), show(&a)));
            }
        }
    }
    out
}

#[tokio::test]
async fn replay_mail() {
    let w = world().await;
    let crm = mail_outputs(&w, ReadPath::Crm).await;
    expect(&crm, "admin CrmPerson P-1", "P-1");
    expect(&crm, "admin CrmCompany C-6", "C-5");
    expect(&crm, "member CrmCompany C-7", "NotFound");
    expect(&crm, "admin CrmPerson P-99", "NotFound");
    let directory = mail_outputs(&w, ReadPath::Directory).await;
    assert_same("mail", &crm, &directory);
}

// ------------------------------------------------------------------------------------- Meetings

fn request(owner: wrapt_core::id::UserId, who: &[&str]) -> ParticipantInput {
    ParticipantInput {
        meeting_ref: "M-1".to_owned(),
        owner_id: owner,
        participants: who
            .iter()
            .map(|email| wrapt_crm_api::Participant {
                email: (*email).to_owned(),
                display_name: None,
            })
            .collect(),
        flags: wrapt_crm_api::MatchFlags::default(),
    }
}

/// The participant lists: `(label, addresses)`. A list never holds an unknown person at a known
/// organization (the CRM path creates it, the Directory matcher does not): see the creation case
/// at the end of `replay_meetings`.
const LISTS: [(&str, &[&str]); 9] = [
    ("internal", &["maya@wrapt.example", "tom@wrapt.example"]),
    ("free mail", &["someone@gmail.com"]),
    ("unknown business domain", &["visitor@unknown-biz.example"]),
    (
        "known company, known person",
        &["ada@kestrel.example", "bo@lumen.example"],
    ),
    (
        "two people, two companies",
        &[
            "ada@kestrel.example",
            "bo@lumen.example",
            "carol.example@lumen.example",
        ],
    ),
    (
        "mixed",
        &[
            "maya@wrapt.example",
            "ada@kestrel.example",
            "someone@gmail.com",
            "visitor@mailinator.com",
            "host@zoom.us",
            "eve@lumen.example",
            "noreply@kestrel.example",
        ],
    ),
    (
        "hidden, trashed, merged",
        &[
            "a@hidden.example",
            "b@trashed.example",
            "hank@lumen.example",
            "hank-old@lumen.example",
        ],
    ),
    ("restricted", &["fay@restricted.example"]),
    ("ignored suggestion", &["visitor@newco.example"]),
];

async fn meetings_outputs(w: &World, path: ReadPath) -> Outputs {
    let mut out = Outputs::new();
    for (who, cx, owner) in [("admin", &w.admin, MAYA), ("member", &w.member, TOM)] {
        for (label, emails) in LISTS {
            let a = meetings_match(&w.t.app.platform, path, cx, &request(owner, emails)).await;
            out.push((format!("{who} {label}"), show(&a)));
        }
    }
    out
}

#[tokio::test]
async fn replay_meetings() {
    let w = world().await;
    let crm = meetings_outputs(&w, ReadPath::Crm).await;
    expect(&crm, "admin known company, known person", "C-1");
    expect(&crm, "admin free mail", "FreeMail");
    expect(&crm, "admin internal", "Internal");
    expect(&crm, "admin hidden, trashed, merged", "P-9");
    let directory = meetings_outputs(&w, ReadPath::Directory).await;
    assert_same("meetings", &crm, &directory);

    // Creation: a new person at a known organization. The CRM path creates the person, the
    // Directory matcher never does (design D1), so this case is excluded from the equality.
    let created = meetings_match(
        &w.t.app.platform,
        ReadPath::Crm,
        &w.admin,
        &request(MAYA, &["newcomer@lumen.example"]),
    )
    .await
    .unwrap();
    assert!(
        created.addresses[0].person.is_some(),
        "the CRM created the person"
    );
}

/// A new person at a known organization: the Directory path links the organization and (release
/// R2, DR5b) creates the person, as the CRM does, as an unadopted record: a Directory person with
/// Meetings as its only source and the legacy CRM rows with origin `directory`. It records no
/// decision (that is a CRM facet).
#[tokio::test]
async fn directory_match_creates_a_new_person_at_a_known_organization() {
    let w = world().await;
    let count = |sql: &'static str| {
        let pool = w.t.test.admin().clone();
        async move {
            sqlx::query_scalar::<_, i64>(sql)
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };
    let (crm_people, directory_people, decisions) = (
        count("SELECT count(*) FROM crm.person").await,
        count("SELECT count(*) FROM directory.person").await,
        count("SELECT count(*) FROM crm.match_decision").await,
    );
    let links = meetings_match(
        &w.t.app.platform,
        ReadPath::Directory,
        &w.admin,
        &request(MAYA, &["newcomer@lumen.example"]),
    )
    .await
    .unwrap();
    assert_eq!(links.companies, ["C-2"], "the organization is linked");
    assert_eq!(links.primary_company.as_deref(), Some("C-2"));
    assert!(
        links.addresses[0].person.is_some(),
        "the person is created at the known organization"
    );
    assert_eq!(links.addresses[0].company.as_deref(), Some("C-2"));
    assert_eq!(
        count("SELECT count(*) FROM directory.person").await,
        directory_people + 1
    );
    assert_eq!(
        count("SELECT count(*) FROM crm.person").await,
        crm_people + 1,
        "the legacy row of the unadopted record"
    );
    assert_eq!(
        count("SELECT count(*) FROM crm.person WHERE origin = 'directory'").await,
        1
    );
    assert_eq!(
        count("SELECT count(*) FROM crm.match_decision").await,
        decisions,
        "no decision is recorded"
    );
}

/// A meeting's own override gives the same links on both paths: to an organization, to nobody,
/// to one that is hidden or restricted (the member cannot read `C-7`), and after it is
/// changed.
#[tokio::test]
async fn replay_meetings_overridden() {
    let w = world().await;
    let crm = wrapt_app::modules::crm::service(&w.t.app.platform);
    for target in [Some("C-2"), None, Some("C-3"), Some("C-7")] {
        let o: SetMatchOverride =
            body(json!({"subject_kind": "meeting", "subject_key": "M-1", "target": target}));
        crm.set_override(&w.admin, o).await.unwrap();
        let crm_out = meetings_outputs(&w, ReadPath::Crm).await;
        let directory = meetings_outputs(&w, ReadPath::Directory).await;
        assert_same(
            &format!("meetings overridden to {target:?}"),
            &crm_out,
            &directory,
        );
        if target == Some("C-2") {
            expect(&crm_out, "admin known company, known person", "C-2");
        }
    }
}

// -------------------------------------------------------------------------------------- Analytics

async fn export_outputs(w: &World, path: ReadPath) -> Outputs {
    let mut out = Outputs::new();
    for table in BaseTable::ALL {
        let rows = analytics_base_rows(&w.t.app.platform, path, table).await;
        out.push((format!("{table:?}"), show(&rows)));
    }
    out
}

#[tokio::test]
async fn replay_analytics_exports() {
    let w = world().await;
    let crm = export_outputs(&w, ReadPath::Crm).await;
    expect(&crm, "CompanyDomains", "kestrel-labs.example");
    expect(&crm, "AccountCompanies", "ws-4");
    expect(&crm, "CompanyRedirects", "C-6");
    expect(&crm, "Companies", "Lumen Works Europe");
    expect(&crm, "PersonEmailKeys", "P-1");
    let directory = export_outputs(&w, ReadPath::Directory).await;
    assert_same("analytics exports", &crm, &directory);
}

/// The key a sync upserts a base row by.
fn base_key(table: BaseTable, row: &serde_json::Value) -> String {
    let f = |k: &str| row[k].to_string();
    match table {
        BaseTable::CompanyDomains => f("domain"),
        BaseTable::CompanyDomainsByProject => format!("{} {}", f("domain"), f("project_id")),
        BaseTable::AccountCompanies => format!("{} {}", f("namespace"), f("account_id")),
        BaseTable::CompanyRedirects => f("from_id"),
        BaseTable::Companies => f("id"),
        BaseTable::PersonEmailKeys => f("email_hmac"),
    }
}

/// After changes through the CRM service, the rows changed since `T` from both sources. The
/// Directory's are the CRM's plus, documented, a `removed` row for a released domain or a
/// replaced address (a closed identifier; the CRM cannot name a deleted row). Everything else is
/// equal, and applying the Directory's rows by key to the state before gives the state after.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn replay_analytics_incremental() {
    use std::collections::BTreeMap;
    use wrapt_core::Timestamp;
    use wrapt_crm_api::{AddDomain, PersonPatch};

    type State = BTreeMap<String, serde_json::Value>;
    async fn full(w: &World, path: ReadPath, table: BaseTable) -> State {
        let rows = analytics_base_rows(&w.t.app.platform, path, table).await;
        rows.unwrap()
            .into_iter()
            .map(|r| (base_key(table, &r), r))
            .collect()
    }

    let w = world().await;
    // The CRM stamps with the app clock, the Directory with the database clock: bring the first
    // to the second, as in production, then change things after `T`.
    let now: Timestamp = sqlx::query_scalar("SELECT now()")
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    w.t.clock.set(now);
    let since = w.t.clock.now();
    let mut before = Vec::new();
    for table in BaseTable::ALL {
        before.push(full(&w, ReadPath::Directory, table).await);
    }
    let tick = || w.t.clock.advance(jiff::SignedDuration::from_secs(2));
    tick();
    let crm = wrapt_app::modules::crm::service(&w.t.app.platform);
    let patch: CompanyPatch = body(json!({"name": "Lumen Works Renamed"}));
    crm.update_company(&w.admin, "C-2", patch, None)
        .await
        .unwrap();
    tick();
    let add: AddDomain = body(json!({"domain": "kestrel-new.example"}));
    crm.add_domain(&w.admin, "C-1", add, None).await.unwrap();
    tick();
    crm.remove_domain(&w.admin, "C-1", "kestrel-labs.example", None)
        .await
        .unwrap();
    tick();
    crm.link_account(&w.admin, "C-2", body(json!({"account_ref": "quince:ws-3"})))
        .await
        .unwrap();
    tick();
    crm.unlink_account(&w.admin, "C-2", "quince:ws-2")
        .await
        .unwrap();
    tick();
    let merge: MergeCompany = body(json!({"into": "C-2"}));
    crm.merge_company(&w.admin, "C-8", merge, None)
        .await
        .unwrap();
    tick();
    let emails: PersonPatch =
        body(json!({"emails": [{"email": "ada.new@kestrel.example", "primary": true}]}));
    crm.update_person(&w.admin, "P-1", emails, None)
        .await
        .unwrap();
    tick();
    let merge: MergePerson = body(json!({"into": "P-2"}));
    crm.merge_person(&w.admin, "P-3", merge, None)
        .await
        .unwrap();
    tick();
    wrapt_app::modules::crm::privacy(&w.t.app.platform)
        .erase(
            &w.system,
            &SubjectIdentifiers {
                emails: Vec::new(),
                person_refs: vec!["P-8".to_owned()],
            },
            EraseMode::Delete,
        )
        .await
        .unwrap();

    let mut superset = Vec::new();
    for (table, dir_before) in BaseTable::ALL.into_iter().zip(before) {
        let platform = &w.t.app.platform;
        let crm_rows = analytics_base_rows_since(platform, ReadPath::Crm, table, Some(since))
            .await
            .unwrap();
        let dir_rows = analytics_base_rows_since(platform, ReadPath::Directory, table, Some(since))
            .await
            .unwrap();
        assert!(
            !crm_rows.is_empty(),
            "{table:?}: the changes reach the CRM's export"
        );
        for row in &crm_rows {
            assert!(
                dir_rows.contains(row),
                "{table:?}: the Directory lacks {row}"
            );
        }
        let extra: Vec<_> = dir_rows.iter().filter(|r| !crm_rows.contains(r)).collect();
        for row in &extra {
            assert_eq!(
                row["removed"], true,
                "{table:?}: an extra row is a removal: {row}"
            );
        }
        if !extra.is_empty() {
            superset.push(format!("{table:?}"));
        }
        // Applying the Directory's rows by key to the state before gives the state after.
        let mut state = dir_before;
        for row in &dir_rows {
            state.insert(base_key(table, row), row.clone());
        }
        let after = full(&w, ReadPath::Directory, table).await;
        for (key, row) in &after {
            assert_eq!(state.get(key), Some(row), "{table:?}: {key} converges");
        }
        for (key, row) in &state {
            // An erased person's addresses are deleted outright in both stores, so neither can
            // name them as removed (the erasure flow and the sync's full refresh clear them).
            let erased = row["person_key"] == "P-8";
            if !after.contains_key(key) && !erased {
                assert_eq!(row["removed"], true, "{table:?}: {key} is a removal");
            }
        }
    }
    // The documented supersets: a released domain and a replaced address.
    assert!(
        superset
            .iter()
            .all(|s| s.starts_with("CompanyDomains") || s.starts_with("PersonEmailKeys")),
        "unexpected superset: {superset:?}"
    );
}

// --------------------------------------------------------------------------------- Domain rules

/// Addresses and domains of the rules fixture: seeded free-mail, disposable and ignored rules, an
/// ignored suggestion, the internal domain (also as a subdomain), a subdomain of a company's
/// domain, and the match overrides.
pub const RULE_HINTS: [&str; 16] = [
    "a@gmail.com",
    "a@outlook.com",
    "gmail.com",
    "a@mailinator.com",
    "zoom.us",
    "a@calendly.com",
    "newco.example",
    "a@newco.example",
    "wrapt.example",
    "a@wrapt.example",
    "a@mail.wrapt.example",
    "a@mail.kestrel.example",
    "override-me@lumen.example",
    "moved.example",
    "who@moved.example",
    "noreply@kestrel.example",
];

async fn rules_outputs(w: &World, path: ReadPath) -> Outputs {
    let companies = revenue_companies(&w.t.app.platform, path);
    let people = campaigns_people_by_email(&w.t.app.platform, path);
    let mut out = Outputs::new();
    for (who, cx) in w.readers() {
        for hint in RULE_HINTS {
            out.push((
                format!("{who} revenue {hint}"),
                show(&companies.resolve(cx, hint).await),
            ));
            out.push((
                format!("{who} campaigns {hint}"),
                show(&people.find_in(cx, hint, None).await),
            ));
        }
    }
    out
}

#[tokio::test]
async fn replay_domain_rules() {
    let w = world().await;
    let crm = rules_outputs(&w, ReadPath::Crm).await;
    expect(&crm, "admin revenue a@gmail.com", "FreeMail");
    expect(&crm, "admin revenue a@mailinator.com", "Disposable");
    expect(&crm, "admin revenue zoom.us", "Ignored");
    expect(&crm, "admin revenue a@newco.example", "Ignored");
    expect(&crm, "admin revenue a@wrapt.example", "Internal");
    expect(&crm, "admin revenue who@moved.example", "Override");
    let directory = rules_outputs(&w, ReadPath::Directory).await;
    assert_same("domain rules", &crm, &directory);
}
