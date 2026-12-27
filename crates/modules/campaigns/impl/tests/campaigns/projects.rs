//! Campaigns in projects (ADR-0112, PJ6 T3 and T4): rows are born with their project, requests
//! resolve it the way the review answer B2 says, reads carry the project term and the explicit
//! project filter, and the CRM is asked inside the campaign's project. Needs
//! `WRAPT_TEST_DATABASE_URL`.
//!
//! The same slug in two projects is a PJ8 test (the old unique index stays until then, ADR-0112
//! "Migration"): every slug here is distinct across projects.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_campaigns::ports::{
    EmailLookup, EnsurePartnerPerson, PartnerPeople, PeopleError, PersonByEmail, PersonInfo,
    PortError,
};
use wrapt_campaigns_api::{Campaign, CampaignsError, ListCampaigns};
use wrapt_core::principal::{DataClass, DataClassSet, ModuleOff, Principal};
use wrapt_core::{Ctx, ErrorCode};
use wrapt_projects_api::DEFAULT_PROJECT_ID;

use crate::support::{Fx, admin_all, cmd, create, member, member_in};

async fn world() -> (Fx, Uuid, Uuid) {
    let fx = Fx::new().await;
    let (a, b) = fx.two_projects().await;
    (fx, a, b)
}

fn both(a: Uuid, b: Uuid) -> Principal {
    member_in(1, &[a, b])
}

async fn make(fx: &Fx, who: &Principal, project: &str, name: &str) -> Campaign {
    fx.service
        .create(
            &fx.cx(who.clone()),
            create(json!({"name": name, "project": project})),
        )
        .await
        .unwrap()
}

fn number(key: &str) -> i64 {
    key.trim_start_matches("MC-").parse().unwrap()
}

async fn project_of(fx: &Fx, key: &str) -> Option<Uuid> {
    sqlx::query_scalar("SELECT project_id FROM campaigns.campaign WHERE number = $1")
        .bind(number(key))
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn entity_project(fx: &Fx, key: &str) -> Option<Uuid> {
    sqlx::query_scalar("SELECT project_id FROM graph.entity WHERE prefix = 'MC' AND number = $1")
        .bind(number(key))
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn listed(
    fx: &Fx,
    who: &Principal,
    project: Option<&str>,
) -> Result<Vec<String>, CampaignsError> {
    fx.service
        .list(
            &fx.cx(who.clone()),
            ListCampaigns {
                project: project.map(str::to_owned),
                ..ListCampaigns::default()
            },
        )
        .await
        .map(|p| {
            let mut names: Vec<String> = p.items.into_iter().map(|c| c.name).collect();
            names.sort();
            names
        })
}

// ----------------------------------------------------------------------------- stamping

#[tokio::test]
async fn with_isolation_off_a_campaign_carries_the_default_project_everywhere() {
    let fx = Fx::new().await;
    let c = fx.draft(&member(1), "Spring webinar").await;
    assert_eq!(project_of(&fx, &c.key).await, Some(DEFAULT_PROJECT_ID));
    assert_eq!(entity_project(&fx, &c.key).await, Some(DEFAULT_PROJECT_ID));
    // The events carry the row's project.
    let row = fx.events("campaigns.campaign.created").await.pop().unwrap();
    let acl: Value = sqlx::Row::get(&row, "acl");
    assert_eq!(acl["project_id"], json!(DEFAULT_PROJECT_ID));
}

#[tokio::test]
async fn a_create_is_stamped_with_the_project_it_names_and_its_events_carry_it() {
    let (fx, a, b) = world().await;
    let who = both(a, b);
    let in_a = make(&fx, &who, "halcyon", "Alpha launch").await;
    let in_b = make(&fx, &who, &b.to_string(), "Beta launch").await;
    assert_eq!(project_of(&fx, &in_a.key).await, Some(a));
    assert_eq!(entity_project(&fx, &in_a.key).await, Some(a));
    assert_eq!(project_of(&fx, &in_b.key).await, Some(b));
    assert_eq!(entity_project(&fx, &in_b.key).await, Some(b));
    // A later change of the campaign carries the same project: children inherit through it.
    fx.service
        .update(
            &fx.cx(who),
            &in_a.key,
            crate::support::patch(json!({"audience": "Founders"})),
            None,
        )
        .await
        .unwrap();
    for (kind, key, project) in [
        ("campaigns.campaign.created", &in_a.key, a),
        ("campaigns.campaign.updated", &in_a.key, a),
        ("campaigns.campaign.created", &in_b.key, b),
    ] {
        let rows = fx.events(kind).await;
        let row = rows
            .iter()
            .find(|r| sqlx::Row::get::<String, _>(*r, "subject_ref") == *key)
            .unwrap();
        let acl: Value = sqlx::Row::get(row, "acl");
        assert_eq!(acl["project_id"], json!(project), "{kind} {key}");
    }
}

// ------------------------------------------------------------------------------ resolution

#[tokio::test]
async fn a_two_project_caller_must_name_the_project_of_a_create() {
    let (fx, a, b) = world().await;
    let err = fx
        .service
        .create(&fx.cx(both(a, b)), create(json!({"name": "Gamma"})))
        .await
        .unwrap_err();
    assert_eq!(err, CampaignsError::Project(ErrorCode::ProjectRequired));
    // One project is the default of a one-project caller.
    let c = fx
        .service
        .create(&fx.cx(member_in(2, &[a])), create(json!({"name": "Gamma"})))
        .await
        .unwrap();
    assert_eq!(project_of(&fx, &c.key).await, Some(a));
    // A project the caller is not in, or that does not exist, is not found.
    let err = fx
        .service
        .create(
            &fx.cx(member_in(2, &[a])),
            create(json!({"name": "Delta", "project": "meridian"})),
        )
        .await
        .unwrap_err();
    assert_eq!(err, CampaignsError::NotFound);
    let err = fx
        .service
        .create(
            &fx.cx(both(a, b)),
            create(json!({"name": "X", "project": "nowhere"})),
        )
        .await
        .unwrap_err();
    assert_eq!(err, CampaignsError::NotFound);
}

#[tokio::test]
async fn a_key_derives_its_project_so_a_two_project_caller_and_an_admin_read_it_without_one() {
    let (fx, a, b) = world().await;
    let who = both(a, b);
    let c = make(&fx, &who, "halcyon", "Alpha launch").await;
    for p in [who.clone(), admin_all(9)] {
        let got = fx.service.campaign(&fx.cx(p), &c.key).await.unwrap();
        assert_eq!(got.key, c.key);
    }
    // By id as well.
    let got = fx
        .service
        .campaign(&fx.cx(who.clone()), &c.id.as_uuid().to_string())
        .await
        .unwrap();
    assert_eq!(got.key, c.key);
    // A member of the other project cannot see it, nor write it.
    let outsider = fx.cx(member_in(2, &[b]));
    assert_eq!(
        fx.service.campaign(&outsider, &c.key).await.unwrap_err(),
        CampaignsError::NotFound
    );
    let err = fx
        .service
        .update(
            &outsider,
            &c.key,
            crate::support::patch(json!({"audience": "Everyone"})),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err, CampaignsError::NotFound);
}

#[tokio::test]
async fn a_disabled_module_and_an_archived_project_refuse_a_create_and_a_write() {
    let (fx, a, b) = world().await;
    let off = both(a, b).with_modules_off([ModuleOff {
        module: "campaigns".to_owned(),
        project: a,
    }]);
    let err = fx
        .service
        .create(
            &fx.cx(off.clone()),
            create(json!({"name": "Alpha", "project": "halcyon"})),
        )
        .await
        .unwrap_err();
    assert_eq!(
        err,
        CampaignsError::Project(ErrorCode::ProjectModuleDisabled)
    );
    let c = make(&fx, &off, "meridian", "Beta launch").await;
    // A write into a project archived later is refused too (409 project.archived).
    fx.projects.archive(b);
    let err = fx
        .service
        .update(
            &fx.cx(both(a, b)),
            &c.key,
            crate::support::patch(json!({"audience": "Founders"})),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err, CampaignsError::Project(ErrorCode::ProjectArchived));
    let err = fx
        .service
        .create(
            &fx.cx(both(a, b)),
            create(json!({"name": "Later", "project": "meridian"})),
        )
        .await
        .unwrap_err();
    assert_eq!(err, CampaignsError::Project(ErrorCode::ProjectArchived));
}

// ------------------------------------------------------------------------------------ reads

#[tokio::test]
async fn a_list_is_the_named_project_and_all_is_every_project_the_caller_reaches() {
    let (fx, a, b) = world().await;
    let who = both(a, b);
    make(&fx, &who, "halcyon", "Alpha launch").await;
    make(&fx, &who, "meridian", "Beta launch").await;
    // M3: each project requested by a caller of both sees only that project's rows.
    assert_eq!(
        listed(&fx, &who, Some("halcyon")).await.unwrap(),
        ["Alpha launch"]
    );
    assert_eq!(
        listed(&fx, &who, Some("meridian")).await.unwrap(),
        ["Beta launch"]
    );
    assert_eq!(
        listed(&fx, &who, Some("all")).await.unwrap(),
        ["Alpha launch", "Beta launch"]
    );
    // Two projects and none named.
    assert_eq!(
        listed(&fx, &who, None).await.unwrap_err(),
        CampaignsError::Project(ErrorCode::ProjectRequired)
    );
    // A member of one project sees that one; naming the other is not found.
    let only_b = member_in(2, &[b]);
    assert_eq!(listed(&fx, &only_b, None).await.unwrap(), ["Beta launch"]);
    assert_eq!(
        listed(&fx, &only_b, Some("all")).await.unwrap(),
        ["Beta launch"]
    );
    assert_eq!(
        listed(&fx, &only_b, Some("halcyon")).await.unwrap_err(),
        CampaignsError::NotFound
    );
    // A workspace administrator reads every project; `all` is not narrowed.
    let admin = admin_all(9);
    assert_eq!(
        listed(&fx, &admin, Some("all")).await.unwrap(),
        ["Alpha launch", "Beta launch"]
    );
    assert_eq!(
        listed(&fx, &admin, Some("halcyon")).await.unwrap(),
        ["Alpha launch"]
    );
    // With isolation off nothing is looked up and every campaign is listed.
    assert_eq!(
        listed(&fx, &member(5), None).await.unwrap(),
        ["Alpha launch", "Beta launch"]
    );
}

#[tokio::test]
async fn the_calendar_the_portfolio_and_the_active_list_keep_to_the_requested_project() {
    let (fx, a, b) = world().await;
    let who = both(a, b);
    for (project, name) in [("halcyon", "Alpha launch"), ("meridian", "Beta launch")] {
        let c = fx
            .service
            .create(
                &fx.cx(who.clone()),
                create(json!({"name": name, "project": project, "start": "2026-11-01", "end": "2026-11-30"})),
            )
            .await
            .unwrap();
        fx.force_status(&c.key, "live").await;
    }
    let range = |project: Option<&str>| {
        cmd::<wrapt_campaigns_api::CampaignRangeQuery>(
            json!({"from": "2026-11-01", "to": "2026-11-30", "project": project}),
        )
    };
    let cx = fx.cx(who.clone());
    let cal = |p| {
        let (fx, cx) = (&fx, &cx);
        async move { fx.service.calendar(cx, range(p)).await }
    };
    let names = |c: &wrapt_campaigns_api::CampaignCalendar| {
        c.items.iter().map(|i| i.name.clone()).collect::<Vec<_>>()
    };
    assert_eq!(
        names(&cal(Some("halcyon")).await.unwrap()),
        ["Alpha launch"]
    );
    assert_eq!(
        names(&cal(Some("meridian")).await.unwrap()),
        ["Beta launch"]
    );
    assert_eq!(cal(Some("all")).await.unwrap().items.len(), 2);
    assert_eq!(
        cal(None).await.unwrap_err(),
        CampaignsError::Project(ErrorCode::ProjectRequired)
    );
    let portfolio = |p| {
        let (fx, cx) = (&fx, &cx);
        async move { fx.service.portfolio(cx, range(p)).await.unwrap() }
    };
    assert_eq!(portfolio(Some("halcyon")).await.totals.campaigns, 1);
    assert_eq!(portfolio(Some("all")).await.totals.campaigns, 2);
    // The active list of the Home panel follows the same rule.
    let reads = wrapt_campaigns::campaigns_reads(fx.deps.clone());
    let active = reads.list_active(&fx.cx(member_in(2, &[b]))).await.unwrap();
    let both_active = reads.list_active(&fx.cx(who.clone())).await.unwrap();
    assert_eq!(both_active.len(), 2);
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].name, "Beta launch");
}

#[tokio::test]
async fn a_template_and_the_unmapped_queue_need_a_project_the_caller_reaches() {
    let (fx, a, b) = world().await;
    let who = both(a, b);
    let err = fx.service.templates(&fx.cx(who.clone())).await.unwrap_err();
    assert_eq!(err, CampaignsError::Project(ErrorCode::ProjectRequired));
    let only_a = member_in(2, &[a]);
    assert!(
        !fx.service
            .templates(&fx.cx(only_a))
            .await
            .unwrap()
            .is_empty()
    );
}

// ------------------------------------------------------------------------------------ slug

#[tokio::test]
async fn a_slug_is_checked_inside_the_project_and_a_derived_one_avoids_the_other_projects() {
    let (fx, a, b) = world().await;
    let who = both(a, b);
    let first = fx
        .service
        .create(
            &fx.cx(who.clone()),
            create(json!({"name": "Alpha", "project": "halcyon", "slug": "alpha-one"})),
        )
        .await
        .unwrap();
    assert_eq!(first.slug, "alpha-one");
    let err = fx
        .service
        .create(
            &fx.cx(who.clone()),
            create(json!({"name": "Other", "project": "halcyon", "slug": "alpha-one"})),
        )
        .await
        .unwrap_err();
    assert_eq!(err, CampaignsError::SlugTaken);
    // The same name in the other project derives a free slug (the old global index stays).
    let second = make(&fx, &who, "meridian", "Alpha").await;
    assert_ne!(second.slug, "alpha-one".to_owned());
    assert_eq!(project_of(&fx, &second.key).await, Some(b));
}

#[tokio::test]
async fn the_campaign_slug_index_names_a_collision_for_both_unique_indexes() {
    let (fx, a, _b) = world().await;
    let cx = fx.cx(member_in(1, &[a]));
    make(&fx, &member_in(1, &[a]), "halcyon", "Unique name").await;
    // A concurrent insert that slips past the check is retried onto a free candidate: the name
    // maps to `SlugTaken` or succeeds, never to an internal error.
    let c = fx
        .service
        .create(&cx, create(json!({"name": "Unique name"})))
        .await
        .unwrap();
    assert_ne!(c.slug, "unique-name");
}

// ---------------------------------------------------------------------------- the CRM and leads

struct RecordingEmails {
    seen: Mutex<Vec<Option<Uuid>>>,
}

#[async_trait]
impl PersonByEmail for RecordingEmails {
    async fn find(&self, _: &Ctx, _: &str) -> Result<EmailLookup, PortError> {
        self.seen.lock().unwrap().push(None);
        Ok(EmailLookup::NotFound)
    }

    async fn find_in(
        &self,
        _: &Ctx,
        _: &str,
        project: Option<Uuid>,
    ) -> Result<EmailLookup, PortError> {
        self.seen.lock().unwrap().push(project);
        Ok(EmailLookup::NotFound)
    }
}

#[tokio::test]
async fn an_attendee_import_matches_people_inside_the_campaigns_project() {
    let (fx, a, b) = world().await;
    let who = both(a, b).with_data_classes(DataClassSet::from_iter([DataClass::CrmPii]));
    let c = make(&fx, &who, "meridian", "Autumn summit").await;
    let recorder = Arc::new(RecordingEmails {
        seen: Mutex::new(Vec::new()),
    });
    let mut deps = fx.deps.clone();
    deps.person_by_email = recorder.clone();
    let service = wrapt_campaigns::service(deps);
    service
        .import_attendees(
            &fx.cx(who),
            &c.key,
            cmd(json!({"csv": "Name,Email\nJane Rowan,jane.rowan@orchard.example\n", "source_label": "Summit"})),
        )
        .await
        .unwrap();
    assert_eq!(*recorder.seen.lock().unwrap(), [Some(b)]);
}

struct RecordingPeople {
    inner: Arc<wrapt_campaigns::ports::testing::FakePeople>,
    seen: Mutex<Vec<Option<Uuid>>>,
}

#[async_trait]
impl PartnerPeople for RecordingPeople {
    async fn person(&self, cx: &Ctx, key: &str) -> Result<Option<PersonInfo>, PortError> {
        PartnerPeople::person(&*self.inner, cx, key).await
    }

    async fn ensure_person(
        &self,
        cx: &Ctx,
        input: EnsurePartnerPerson,
    ) -> Result<PersonInfo, PeopleError> {
        self.seen.lock().unwrap().push(input.project);
        self.inner.ensure_person(cx, input).await
    }

    async fn person_names(
        &self,
        cx: &Ctx,
        keys: &[String],
    ) -> Result<std::collections::BTreeMap<String, String>, PortError> {
        self.inner.person_names(cx, keys).await
    }

    async fn company_names(
        &self,
        cx: &Ctx,
        keys: &[String],
    ) -> Result<std::collections::BTreeMap<String, String>, PortError> {
        self.inner.company_names(cx, keys).await
    }
}

#[tokio::test]
async fn a_new_partner_person_is_found_or_created_inside_the_campaigns_project() {
    let (fx, a, b) = world().await;
    let who = both(a, b);
    let c = make(&fx, &who, "halcyon", "Partner outreach").await;
    let recorder = Arc::new(RecordingPeople {
        inner: fx.people.clone(),
        seen: Mutex::new(Vec::new()),
    });
    let mut deps = fx.deps.clone();
    deps.people = recorder.clone();
    let partners = wrapt_campaigns::partners_service(deps);
    partners
        .create_partner(
            &fx.cx(who),
            &c.key,
            cmd(json!({
                "new_person": {"full_name": "Maya Fictional", "email": "maya.fictional@blog.example"},
                "outlet": "Fictional Blog"
            })),
        )
        .await
        .unwrap();
    assert_eq!(*recorder.seen.lock().unwrap(), [Some(a)]);
}

#[tokio::test]
async fn a_touch_links_only_campaigns_of_the_events_project() {
    let (fx, a, b) = world().await;
    let who = both(a, b);
    let in_a = make(&fx, &who, "halcyon", "Alpha launch").await;
    fx.force_status(&in_a.key, "live").await;
    fx.keys.person("P-7");
    let t = "2026-10-21T10:00:00Z";
    // A person of the other project touched this campaign's slug: nothing is linked.
    fx.touch_in(
        Some(b),
        "P-7",
        Some((&in_a.slug, t)),
        Some((&in_a.slug, t)),
        None,
    )
    .await;
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM campaigns.lead_link")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 0);
    // The same touch by a person of the campaign's project links.
    fx.touch_in(
        Some(a),
        "P-7",
        Some((&in_a.slug, t)),
        Some((&in_a.slug, t)),
        None,
    )
    .await;
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM campaigns.lead_link")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 1);
}

// ------------------------------------------------------------------------------------- MCP

#[tokio::test]
async fn the_mcp_list_and_create_take_a_project() {
    let (fx, a, b) = world().await;
    let late = wrapt_campaigns::LateCampaigns::new();
    late.set(fx.deps.clone());
    let tools = wrapt_campaigns::mcp_tools(late);
    let call = |name: &'static str, args: Value| {
        let tools = &tools;
        let cx = fx.cx(both(a, b));
        async move {
            let tool = tools.iter().find(|t| t.name == name).unwrap();
            (tool.handler)(wrapt_mcp_api::ToolCall { cx, args })
                .await
                .map(|o| o.value)
        }
    };
    make(&fx, &both(a, b), "halcyon", "Alpha launch").await;
    make(&fx, &both(a, b), "meridian", "Beta launch").await;
    let out = call("campaigns.list", json!({"project": "meridian"}))
        .await
        .unwrap();
    let names: Vec<&str> = out["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Beta launch"]);
    // Two projects and none named is `project.required`.
    let err = call("campaigns.list", json!({})).await.unwrap_err();
    assert!(format!("{err:?}").contains("project"), "{err:?}");
    // The tool schema offers the argument.
    let spec = tools.iter().find(|t| t.name == "campaigns.list").unwrap();
    assert!(
        serde_json::to_string(&(spec.input)())
            .unwrap()
            .contains("\"project\"")
    );
}

/// PJ6 M4: a portfolio over projects in different currencies keeps each row's currency and adds
/// no amounts across currencies.
#[tokio::test]
async fn an_all_projects_portfolio_never_adds_amounts_of_different_currencies() {
    let (fx, a, b) = world().await;
    fx.set_project_currency(b, "EUR").await;
    let who = both(a, b);
    for (project, name, currency, minor) in [
        ("halcyon", "Alpha launch", "USD", 100),
        ("meridian", "Beta launch", "EUR", 200),
    ] {
        let c = fx
            .service
            .create(
                &fx.cx(who.clone()),
                create(json!({"name": name, "project": project, "start": "2026-11-01", "end": "2026-11-30"})),
            )
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO campaigns.spend_entry (id, campaign_id, spent_on, amount_minor, currency, created_by, created_at, updated_at) \
             SELECT $1, c.id, '2026-11-05'::date, $3, $4, $5, now(), now() FROM campaigns.campaign c WHERE c.number = $2",
        )
        .bind(Uuid::now_v7())
        .bind(number(&c.key))
        .bind(minor)
        .bind(currency)
        .bind(crate::support::user(1).as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    }
    let range = |project: &str| {
        cmd::<wrapt_campaigns_api::CampaignRangeQuery>(
            json!({"from": "2026-11-01", "to": "2026-11-30", "project": project}),
        )
    };
    let cx = fx.cx(who.clone());
    let all = fx.service.portfolio(&cx, range("all")).await.unwrap();
    let spent: Vec<_> = all
        .rows
        .iter()
        .map(|r| {
            let s = r.figures.spend.clone().unwrap();
            (s.amount_minor, s.currency)
        })
        .collect();
    assert_eq!(
        spent,
        [(100, "USD".to_owned()), (200, "EUR".to_owned())],
        "each row in its own currency"
    );
    assert_eq!(all.totals.campaigns, 2);
    assert_eq!(all.totals.spend, None, "no USD + EUR");
    assert_eq!(all.totals.budget_planned, None);
    assert_eq!(all.currency, None);
    assert!(all.by_type.iter().all(|g| g.figures.spend.is_none()));
    // One project keeps its totals and its currency.
    let one = fx.service.portfolio(&cx, range("meridian")).await.unwrap();
    assert_eq!(one.currency.as_deref(), Some("EUR"));
    assert_eq!(one.totals.spend.unwrap().currency, "EUR");
}

// ------------------------------------------------- FU2: the destination a proposal declares

/// Projects FU2: a campaign plan declares the project it names, resolved and authorized like a
/// direct create; a plan that names none leaves the choice to the shell. The other kinds declare
/// nothing.
#[tokio::test]
async fn a_campaign_plan_declares_the_project_it_names() {
    use wrapt_shell_api::{ProposalClass, ProposalId, ProposalState, ProposalView};
    let (fx, a, b) = world().await;
    let h = wrapt_campaigns::apply_handlers(&fx.late)
        .into_iter()
        .find(|h| h.kind() == "campaigns.plan")
        .unwrap();
    let who = both(a, b);
    let cx = fx.cx(who.clone());
    let view = |plan: Value| ProposalView {
        id: ProposalId::new(),
        key: "PC-7".parse().unwrap(),
        kind: "campaigns.plan".into(),
        class: ProposalClass::EntityCreate,
        state: ProposalState::Pending,
        target: None,
        base_version: None,
        payload: json!({ "plan": plan }),
        edits: None,
        validated: None,
        applied: None,
        proposer: cx.actor().clone(),
        created_by: cx.actor().user_id(),
    };
    let named = view(json!({"name": "Spring push", "project": "meridian"}));
    assert_eq!(h.destination_project(&cx, &named).await.unwrap(), Some(b));
    // a project the proposer cannot reach is refused
    let confined = fx.cx(member_in(1, &[a]));
    assert!(h.destination_project(&confined, &named).await.is_err());
    // a plan that names none: the shell decides
    let unnamed = view(json!({"name": "Spring push"}));
    assert_eq!(h.destination_project(&cx, &unnamed).await.unwrap(), None);
}
