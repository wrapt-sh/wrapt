//! Reads, the module gate and write checks per project (ADR-0112, PJ4 T3, T3b, T5): the project
//! term of the predicate over `meetings.meeting`, the `project` list parameter, the optional
//! `project` field of the DTOs, a guest's meetings, and `409 project.archived`.

use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::{ModuleOff, Principal, PrincipalKind, ProjectSet, Role};
use wrapt_core::{Actor, Ctx};
use wrapt_db::Schema;
use wrapt_meetings::{CreatedFrom, NewMeeting, create_meeting};
use wrapt_meetings_api::MeetingsError;
use wrapt_meetings_api::dto::{ActionItemsQuery, ListMeetings, ListSeries, PatchMeeting};

use super::support::{Fx, user};

const ZOE: u128 = 1;
const TOM: u128 = 2;
const SAM: u128 = 3;
const MAYA: u128 = 4;
const GUEST: u128 = 5;

pub(super) struct Two {
    pub(super) f: Fx,
    pub(super) alpha: Uuid,
    pub(super) beta: Uuid,
}

pub(super) async fn project(f: &Fx, slug: &str, archived: bool) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO projects.project (id, slug, name) VALUES ($1, $2, $2)")
        .bind(id)
        .bind(slug)
        .execute(f.test.admin())
        .await
        .unwrap();
    f.projects.register(id, slug, archived);
    id
}

/// Two projects and one standard meeting in each, titled after it.
pub(super) async fn two() -> Two {
    let f = Fx::new().await;
    let alpha = project(&f, "alpha", false).await;
    let beta = project(&f, "beta", false).await;
    f.projects.isolation(true);
    meeting_in(&f, "Alpha sync", alpha).await;
    meeting_in(&f, "Beta sync", beta).await;
    Two { f, alpha, beta }
}

pub(super) async fn meeting_in(f: &Fx, title: &str, project_id: Uuid) -> Uuid {
    let cx = f.cx();
    let mut tx = wrapt_db::Tx::begin(&f.deps.db, Schema::new("meetings"), &cx)
        .await
        .unwrap();
    let (id, _) = create_meeting(
        &f.graph,
        &mut tx,
        &cx,
        NewMeeting {
            title: title.to_owned(),
            created_from: CreatedFrom::Granola,
            source_event_id: None,
            acl: wrapt_graph::Acl::org(),
            project_id: Some(project_id),
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    id.as_uuid()
}

pub(super) fn who(f: &Fx, n: u128, role: Role, projects: ProjectSet, off: &[(&str, Uuid)]) -> Ctx {
    let principal = Principal::new(user(n), role, PrincipalKind::Session)
        .with_projects(projects)
        .with_modules_off(off.iter().map(|(m, p)| ModuleOff {
            module: (*m).to_owned(),
            project: *p,
        }));
    Ctx::builder(
        Actor::User {
            user_id: UserId::from_uuid(user(n).as_uuid()),
        },
        principal,
        f.clock.clone(),
    )
    .build()
    .unwrap()
}

pub(super) fn member(f: &Fx, n: u128, projects: &[Uuid]) -> Ctx {
    who(
        f,
        n,
        Role::Member,
        ProjectSet::list(projects.iter().copied()),
        &[],
    )
}

fn list(project: Option<&str>) -> ListMeetings {
    ListMeetings {
        project: project.map(str::to_owned),
        ..ListMeetings::default()
    }
}

async fn titles(f: &Fx, cx: &Ctx, q: ListMeetings) -> Vec<String> {
    let mut t: Vec<String> = f
        .svc
        .list(cx, q)
        .await
        .unwrap()
        .items
        .into_iter()
        .map(|m| m.title)
        .collect();
    t.sort();
    t
}

// ---- lists ---------------------------------------------------------------------------------------

#[tokio::test]
async fn a_member_lists_only_their_projects_meetings_and_rows_carry_the_project() {
    let t = two().await;
    let zoe = member(&t.f, ZOE, &[t.alpha]);
    assert_eq!(titles(&t.f, &zoe, list(None)).await, ["Alpha sync"]);
    assert_eq!(
        titles(&t.f, &zoe, list(Some("alpha"))).await,
        ["Alpha sync"]
    );
    assert_eq!(titles(&t.f, &zoe, list(Some("all"))).await, ["Alpha sync"]);
    let page = t.f.svc.list(&zoe, list(Some("alpha"))).await.unwrap();
    let chip = page.items[0].project.clone().unwrap();
    assert_eq!((chip.slug.as_str(), chip.id), ("alpha", t.alpha));
}

#[tokio::test]
async fn a_project_the_caller_is_not_in_is_not_found_and_a_non_member_sees_nothing() {
    let t = two().await;
    let zoe = member(&t.f, ZOE, &[t.alpha]);
    assert_eq!(
        t.f.svc.list(&zoe, list(Some("beta"))).await.unwrap_err(),
        MeetingsError::NotFound
    );
    assert_eq!(
        t.f.svc.list(&zoe, list(Some("nowhere"))).await.unwrap_err(),
        MeetingsError::NotFound
    );
    let nobody = member(&t.f, TOM, &[]);
    assert!(titles(&t.f, &nobody, list(Some("all"))).await.is_empty());
}

#[tokio::test]
async fn a_caller_with_two_projects_must_name_one_and_all_lists_both() {
    let t = two().await;
    let sam = member(&t.f, SAM, &[t.alpha, t.beta]);
    assert_eq!(
        t.f.svc.list(&sam, list(None)).await.unwrap_err(),
        MeetingsError::ProjectRequired
    );
    assert_eq!(titles(&t.f, &sam, list(Some("beta"))).await, ["Beta sync"]);
    assert_eq!(
        titles(&t.f, &sam, list(Some("all"))).await,
        ["Alpha sync", "Beta sync"]
    );
}

#[tokio::test]
async fn a_workspace_admin_lists_every_project() {
    let t = two().await;
    let maya = who(&t.f, MAYA, Role::Admin, ProjectSet::All, &[]);
    assert_eq!(
        titles(&t.f, &maya, list(Some("all"))).await,
        ["Alpha sync", "Beta sync"]
    );
    assert_eq!(titles(&t.f, &maya, list(Some("beta"))).await, ["Beta sync"]);
}

#[tokio::test]
async fn a_prj_token_style_principal_with_one_project_needs_no_parameter() {
    let t = two().await;
    let one = member(&t.f, SAM, &[t.beta]);
    assert_eq!(titles(&t.f, &one, list(None)).await, ["Beta sync"]);
}

#[tokio::test]
async fn isolation_off_reads_everything_without_a_project_field() {
    let t = two().await;
    t.f.projects.isolation(false);
    let cx = t.f.session(ZOE, Role::Member);
    let page = t.f.svc.list(&cx, list(None)).await.unwrap();
    assert_eq!(page.items.len(), 2);
    assert!(page.items.iter().all(|m| m.project.is_none()));
    let json = serde_json::to_value(&page.items[0]).unwrap();
    assert!(json.get("project").is_none());
}

#[tokio::test]
async fn reading_a_meeting_by_key_in_another_project_is_not_found() {
    let t = two().await;
    let zoe = member(&t.f, ZOE, &[t.alpha]);
    assert!(t.f.svc.get(&zoe, "M-1").await.is_ok());
    assert_eq!(
        t.f.svc.get(&zoe, "M-2").await.unwrap_err(),
        MeetingsError::NotFound
    );
}

// ---- the module gate ------------------------------------------------------------------------------

#[tokio::test]
async fn meetings_off_in_a_project_hides_its_meetings_and_names_the_gate() {
    let t = two().await;
    let off = [("meetings", t.beta)];
    let sam = who(
        &t.f,
        SAM,
        Role::Member,
        ProjectSet::list([t.alpha, t.beta]),
        &off,
    );
    assert_eq!(titles(&t.f, &sam, list(Some("all"))).await, ["Alpha sync"]);
    assert_eq!(
        t.f.svc.list(&sam, list(Some("beta"))).await.unwrap_err(),
        MeetingsError::ProjectModuleDisabled
    );
    assert_eq!(
        t.f.svc.get(&sam, "M-2").await.unwrap_err(),
        MeetingsError::NotFound
    );
}

#[tokio::test]
async fn a_caller_whose_only_project_has_meetings_off_gets_the_gate_everywhere() {
    let t = two().await;
    let tom = who(
        &t.f,
        TOM,
        Role::Member,
        ProjectSet::list([t.beta]),
        &[("meetings", t.beta)],
    );
    assert_eq!(
        t.f.svc.ensure_enabled(&tom).await.unwrap_err(),
        MeetingsError::ProjectModuleDisabled
    );
    assert_eq!(
        t.f.svc.list(&tom, list(None)).await.unwrap_err(),
        MeetingsError::ProjectModuleDisabled
    );
}

// ---- actions and series ------------------------------------------------------------------------------

pub(super) async fn action_in(f: &Fx, meeting: Uuid, text: &str) {
    sqlx::query("INSERT INTO meetings.action_item (id, meeting_id, text) VALUES ($1, $2, $3)")
        .bind(Uuid::now_v7())
        .bind(meeting)
        .bind(text)
        .execute(f.test.admin())
        .await
        .unwrap();
}

#[tokio::test]
async fn action_items_follow_the_project_filter() {
    let t = two().await;
    let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM meetings.meeting ORDER BY number")
        .fetch_all(t.f.test.admin())
        .await
        .unwrap();
    action_in(&t.f, ids[0], "Send the alpha deck").await;
    action_in(&t.f, ids[1], "Send the beta deck").await;
    let sam = member(&t.f, SAM, &[t.alpha, t.beta]);
    let q = |p: Option<&str>| ActionItemsQuery {
        project: p.map(str::to_owned),
        ..ActionItemsQuery::default()
    };
    let one = t.f.svc.action_items(&sam, q(Some("beta"))).await.unwrap();
    assert_eq!(one.items.len(), 1);
    assert_eq!(one.items[0].item.text, "Send the beta deck");
    assert_eq!(one.items[0].project.as_ref().unwrap().slug, "beta");
    let all = t.f.svc.action_items(&sam, q(Some("all"))).await.unwrap();
    assert_eq!(all.items.len(), 2);
    let zoe = member(&t.f, ZOE, &[t.alpha]);
    let mine = t.f.svc.action_items(&zoe, q(None)).await.unwrap();
    assert_eq!(mine.items.len(), 1);
    assert_eq!(mine.items[0].item.text, "Send the alpha deck");
}

#[tokio::test]
async fn a_series_lists_in_its_visible_occurrences_project_only() {
    let t = two().await;
    let series = Uuid::now_v7();
    sqlx::query("INSERT INTO meetings.series (id, ical_uid, title, project_id) VALUES ($1, 'uid-s', 'Weekly', $2)")
        .bind(series)
        .bind(t.alpha)
        .execute(t.f.test.admin())
        .await
        .unwrap();
    // The series' first meeting is in alpha; a later occurrence in beta links to the same row.
    sqlx::query("UPDATE meetings.meeting SET series_id = $1")
        .bind(series)
        .execute(t.f.test.admin())
        .await
        .unwrap();
    let q = |p: &str| ListSeries {
        project: Some(p.to_owned()),
        ..ListSeries::default()
    };
    let tom = member(&t.f, TOM, &[t.beta]);
    let zoe = member(&t.f, ZOE, &[t.alpha]);
    let in_beta = t.f.svc.list_series(&tom, q("beta")).await.unwrap();
    assert_eq!(in_beta.items[0].occurrences, 1, "only the beta occurrence");
    let in_alpha = t.f.svc.list_series(&zoe, q("alpha")).await.unwrap();
    assert_eq!(
        in_alpha.items[0].occurrences, 1,
        "only the alpha occurrence"
    );
    assert_eq!(in_alpha.items[0].project.as_ref().unwrap().slug, "alpha");
    // The series' home project is alpha; beta-only Tom gets no alpha chip, in the list
    // or in the detail.
    assert!(in_beta.items[0].project.is_none(), "{:?}", in_beta.items[0]);
    let detail = t.f.svc.get_series(&tom, series).await.unwrap();
    assert!(detail.row.project.is_none(), "{:?}", detail.row.project);
    let all = t.f.svc.list_series(&tom, q("all")).await.unwrap();
    assert!(all.items[0].project.is_none());
    let seen = t.f.svc.get_series(&zoe, series).await.unwrap();
    assert_eq!(seen.row.project.as_ref().unwrap().slug, "alpha");
}

async fn shared_series(t: &Two) -> Uuid {
    let series = Uuid::now_v7();
    sqlx::query("INSERT INTO meetings.series (id, ical_uid, title, project_id) VALUES ($1, 'uid-w', 'Weekly', $2)")
        .bind(series)
        .bind(t.alpha)
        .execute(t.f.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE meetings.meeting SET series_id = $1")
        .bind(series)
        .execute(t.f.test.admin())
        .await
        .unwrap();
    series
}

async fn attendee(f: &Fx, meeting_title: &str, n: u128) {
    sqlx::query(
        "INSERT INTO meetings.participant \
         (id, meeting_id, display_name, email, user_id, internal, role, attended) \
         SELECT $1, id, 'Att Example', 'att' || $2::text || '@x.example', $2, true, 'invitee', true \
         FROM meetings.meeting WHERE title = $3",
    )
    .bind(Uuid::now_v7())
    .bind(user(n).as_uuid())
    .bind(meeting_title)
    .execute(f.test.admin())
    .await
    .unwrap();
}

fn skip() -> wrapt_meetings_api::dto::PatchSeries {
    wrapt_meetings_api::dto::PatchSeries {
        import_mode: Some(wrapt_meetings_api::SeriesImportMode::Skip),
        one_on_one_standard: None,
        auto_create_tasks: None,
    }
}

#[tokio::test]
async fn series_settings_need_the_project_of_every_affected_occurrence() {
    let t = two().await;
    let series = shared_series(&t).await;
    attendee(&t.f, "Beta sync", TOM).await;
    attendee(&t.f, "Alpha sync", ZOE).await;
    attendee(&t.f, "Alpha sync", SAM).await;
    attendee(&t.f, "Beta sync", SAM).await;
    // Beta-only Tom attends a beta occurrence of alpha's series: he must not change it.
    let tom = member(&t.f, TOM, &[t.beta]);
    assert_eq!(
        t.f.svc
            .update_series(&tom, series, skip(), None)
            .await
            .unwrap_err(),
        MeetingsError::NotFound
    );
    // Alpha-only Zoe would change the beta occurrences' fate as well.
    let zoe = member(&t.f, ZOE, &[t.alpha]);
    assert_eq!(
        t.f.svc
            .update_series(&zoe, series, skip(), None)
            .await
            .unwrap_err(),
        MeetingsError::NotFound
    );
    let mode: String = sqlx::query_scalar("SELECT import_mode FROM meetings.series WHERE id = $1")
        .bind(series)
        .fetch_one(t.f.test.admin())
        .await
        .unwrap();
    assert_eq!(mode, "default");
    // Sam is a member of both and may.
    let sam = member(&t.f, SAM, &[t.alpha, t.beta]);
    t.f.svc
        .update_series(&sam, series, skip(), None)
        .await
        .unwrap();
}

#[tokio::test]
async fn series_settings_in_an_archived_project_are_a_conflict() {
    let f = Fx::new().await;
    let old = project(&f, "old", true).await;
    f.projects.isolation(true);
    meeting_in(&f, "Old sync", old).await;
    let series = Uuid::now_v7();
    sqlx::query("INSERT INTO meetings.series (id, ical_uid, title, project_id) VALUES ($1, 'uid-o', 'Weekly', $2)")
        .bind(series)
        .bind(old)
        .execute(f.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE meetings.meeting SET series_id = $1")
        .bind(series)
        .execute(f.test.admin())
        .await
        .unwrap();
    attendee(&f, "Old sync", ZOE).await;
    let zoe = member(&f, ZOE, &[old]);
    assert_eq!(
        f.svc
            .update_series(&zoe, series, skip(), None)
            .await
            .unwrap_err(),
        MeetingsError::ProjectArchived
    );
}

// ---- guests (decision 9) -----------------------------------------------------------------------------

async fn attended(f: &Fx, meeting: Uuid, n: u128) {
    sqlx::query(
        "INSERT INTO meetings.participant \
         (id, meeting_id, display_name, email, user_id, internal, role, attended) \
         VALUES ($1, $2, 'Guest Example', 'guest@x.example', $3, false, 'invitee', true)",
    )
    .bind(Uuid::now_v7())
    .bind(meeting)
    .bind(user(n).as_uuid())
    .execute(f.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn a_guest_reads_an_attended_meeting_only_inside_their_projects_and_while_meetings_is_on() {
    let t = two().await;
    let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM meetings.meeting ORDER BY number")
        .fetch_all(t.f.test.admin())
        .await
        .unwrap();
    attended(&t.f, ids[0], GUEST).await;
    attended(&t.f, ids[1], GUEST).await;
    let guest = |projects: &[Uuid], off: &[(&str, Uuid)]| {
        who(
            &t.f,
            GUEST,
            Role::Guest,
            ProjectSet::list(projects.iter().copied()),
            off,
        )
    };
    assert_eq!(
        titles(&t.f, &guest(&[t.alpha], &[]), list(Some("all"))).await,
        ["Alpha sync"],
        "attended B but not a member of B"
    );
    assert_eq!(
        titles(&t.f, &guest(&[t.alpha, t.beta], &[]), list(Some("all"))).await,
        ["Alpha sync", "Beta sync"]
    );
    let off = [("meetings", t.alpha)];
    assert_eq!(
        titles(&t.f, &guest(&[t.alpha, t.beta], &off), list(Some("all"))).await,
        ["Beta sync"],
        "Meetings off in alpha hides the attended alpha meeting"
    );
    assert!(t.f.svc.get(&guest(&[t.alpha], &[]), "M-2").await.is_err());
}

// ---- writes (T5) ----------------------------------------------------------------------------------------

fn retitle() -> PatchMeeting {
    PatchMeeting {
        title: Some("Renamed".to_owned()),
        ..PatchMeeting::default()
    }
}

#[tokio::test]
async fn a_write_in_an_archived_project_is_a_conflict_and_a_non_member_gets_not_found() {
    let f = Fx::new().await;
    let live = project(&f, "live", false).await;
    let old = project(&f, "old", true).await;
    f.projects.isolation(true);
    meeting_in(&f, "Live sync", live).await;
    meeting_in(&f, "Old sync", old).await;
    let zoe = member(&f, ZOE, &[live, old]);
    let renamed = f.svc.update_meeting(&zoe, "M-1", retitle(), None).await;
    // The meeting owner rule applies to the title too only for visibility; a title edit by a
    // member of the project passes the platform decision.
    assert!(renamed.is_ok(), "{renamed:?}");
    assert_eq!(
        f.svc
            .update_meeting(&zoe, "M-2", retitle(), None)
            .await
            .unwrap_err(),
        MeetingsError::ProjectArchived
    );
    let tom = member(&f, TOM, &[live]);
    assert_eq!(
        f.svc
            .update_meeting(&tom, "M-2", retitle(), None)
            .await
            .unwrap_err(),
        MeetingsError::NotFound
    );
}

// ---- recorder (decision 11) -----------------------------------------------------------------------------

#[tokio::test]
async fn the_recorder_counts_only_the_resolved_projects_meetings() {
    let t = two().await;
    let now = t.f.cx().now();
    sqlx::query("UPDATE meetings.meeting SET record_decision = 'skip', updated_at = $1")
        .bind(now)
        .execute(t.f.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE meetings.meeting SET record_decision = 'import' WHERE title = 'Beta sync'")
        .execute(t.f.test.admin())
        .await
        .unwrap();
    let zoe = member(&t.f, ZOE, &[t.alpha]);
    let a = t.f.svc.recorder(&zoe, None).await.unwrap();
    assert_eq!(a.skipped_30d, 1);
    // A second skipped meeting in beta does not change alpha's number.
    sqlx::query("UPDATE meetings.meeting SET record_decision = 'skip' WHERE title = 'Beta sync'")
        .execute(t.f.test.admin())
        .await
        .unwrap();
    let a = t.f.svc.recorder(&zoe, Some("alpha".into())).await.unwrap();
    assert_eq!(a.skipped_30d, 1);
    let tom = member(&t.f, TOM, &[t.beta]);
    assert_eq!(t.f.svc.recorder(&tom, None).await.unwrap().skipped_30d, 1);
    assert_eq!(
        t.f.svc
            .recorder(&zoe, Some("beta".into()))
            .await
            .unwrap_err(),
        MeetingsError::NotFound
    );
}

// ---- attach and merge (decision 10) -----------------------------------------------------------------------

use super::support::google::Cal;
use super::support::notes::{BEN, NoteSpec};

fn growth_event(id: &str) -> Cal {
    Cal::new(id, "2026-10-20T10:00:00Z", "2026-10-20T10:30:00Z")
        .titled("Fictional growth sync")
        .with_attendees(vec![
            ("ada@wrapt.example", "accepted"),
            ("ben@wrapt.example", "accepted"),
        ])
}

async fn live_projects(f: &Fx) -> Vec<(Uuid, Option<Uuid>, i64)> {
    sqlx::query_as(
        "SELECT m.id, m.project_id, (SELECT count(*) FROM meetings.capture c WHERE c.meeting_id = m.id) \
         FROM meetings.meeting m WHERE m.merged_into IS NULL ORDER BY m.number",
    )
    .fetch_all(f.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn two_copies_of_one_conference_in_different_projects_stay_two_meetings() {
    let f = Fx::new().await;
    let alpha = project(&f, "alpha", false).await;
    let beta = project(&f, "beta", false).await;
    f.projects.isolation(true);
    f.projects.member_of(user(1).as_uuid(), &[alpha]);
    f.projects.member_of(user(2).as_uuid(), &[beta]);
    // Ada's note and Ben's note of the same call each start a meeting in their own project, then
    // both calendar copies of that call arrive.
    f.put_and_sync(&NoteSpec::growth("not_x1", "evt-x1")).await;
    let mut ben = NoteSpec::growth("not_x2", "evt-x2");
    ben.owner = BEN;
    f.put_and_sync(&ben).await;
    f.cal(&growth_event("evt-x1")).await;
    f.cal(&growth_event("evt-x2").by(2)).await;
    let live = live_projects(&f).await;
    assert_eq!(live.len(), 2, "no merge across projects: {live:?}");
    assert_eq!(live[0].1, Some(alpha));
    assert_eq!(live[1].1, Some(beta));
    assert!(
        live.iter().all(|(_, _, captures)| *captures == 1),
        "{live:?}"
    );
}

#[tokio::test]
async fn two_copies_of_one_conference_in_one_project_still_merge() {
    let f = Fx::new().await;
    let alpha = project(&f, "alpha", false).await;
    f.projects.isolation(true);
    f.projects.member_of(user(1).as_uuid(), &[alpha]);
    f.projects.member_of(user(2).as_uuid(), &[alpha]);
    f.put_and_sync(&NoteSpec::growth("not_y1", "evt-y1")).await;
    let mut ben = NoteSpec::growth("not_y2", "evt-y2");
    ben.owner = BEN;
    f.put_and_sync(&ben).await;
    f.cal(&growth_event("evt-y1")).await;
    f.cal(&growth_event("evt-y2").by(2)).await;
    let live = live_projects(&f).await;
    assert_eq!(live.len(), 1, "{live:?}");
    assert_eq!(live[0].2, 2);
}

#[tokio::test]
async fn a_note_attaches_to_the_calendar_meeting_and_keeps_its_project() {
    let f = Fx::new().await;
    let alpha = project(&f, "alpha", false).await;
    let beta = project(&f, "beta", false).await;
    f.projects.isolation(true);
    f.projects.member_of(user(1).as_uuid(), &[alpha]);
    f.projects.member_of(user(2).as_uuid(), &[beta]);
    f.cal(&growth_event("evt-z1")).await;
    // Ben's note of the same event arrives later: it attaches to Ada's meeting, which stays in
    // alpha; content is never moved to beta.
    let mut ben = NoteSpec::growth("not_z1", "evt-z1");
    ben.owner = BEN;
    f.put_and_sync(&ben).await;
    let live = live_projects(&f).await;
    assert_eq!(live.len(), 1, "{live:?}");
    assert_eq!(live[0].1, Some(alpha));
    assert_eq!(live[0].2, 1);
}
