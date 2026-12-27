//! Meetings shared with other projects (ADR-0112, PJ4S): `share` and `unshare`, the shared arm of
//! the reads, the refusals, audit and event, the restricted and archive rules, the sync job and
//! what a reader who reaches a meeting only through a share does not see.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::principal::{ProjectSet, Role};
use wrapt_events::{Emitter, EventDraft, Subject};
use wrapt_meetings::{PROJECT_ARCHIVED_CONSUMER, SHARED_PROJECTS_SYNC_KIND};
use wrapt_meetings_api::MeetingVisibility;
use wrapt_meetings_api::MeetingsError;
use wrapt_meetings_api::dto::{ListMeetings, PatchMeeting};
use wrapt_projects_api::events::{PROJECT_ARCHIVED, ProjectArchivedV1};

use super::project_reads::{Two, member, project, two, who};
use super::support::{Fx, user};

const ZOE: u128 = 1;
const TOM: u128 = 2;
const SAM: u128 = 3;

fn list(project: &str) -> ListMeetings {
    ListMeetings {
        project: Some(project.to_owned()),
        ..ListMeetings::default()
    }
}

async fn titles(f: &Fx, cx: &Ctx, project: &str) -> Vec<String> {
    let mut t: Vec<String> = f
        .svc
        .list(cx, list(project))
        .await
        .unwrap()
        .items
        .into_iter()
        .map(|m| m.title)
        .collect();
    t.sort();
    t
}

/// Sam (alpha and beta) shares the alpha meeting `M-1` with beta.
async fn shared() -> Two {
    let t = two().await;
    let sam = member(&t.f, SAM, &[t.alpha, t.beta]);
    let done = t.f.svc.share(&sam, "M-1", "beta").await.unwrap();
    assert!(done.changed);
    t
}

async fn count(f: &Fx, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql)
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

async fn shares_of(f: &Fx, key_number: i64) -> (Vec<Uuid>, Vec<Uuid>, Vec<Uuid>) {
    let mut table: Vec<Uuid> = sqlx::query_scalar(
        "SELECT p.project_id FROM meetings.meeting_project p \
         JOIN meetings.meeting m ON m.id = p.meeting_id WHERE m.number = $1",
    )
    .bind(key_number)
    .fetch_all(f.test.admin())
    .await
    .unwrap();
    table.sort_unstable();
    let local: Vec<Uuid> =
        sqlx::query_scalar("SELECT shared_project_ids FROM meetings.meeting WHERE number = $1")
            .bind(key_number)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    let graph: Vec<Uuid> = sqlx::query_scalar(
        "SELECT e.shared_project_ids FROM graph.entity e \
         JOIN meetings.meeting m ON m.id = e.id WHERE m.number = $1",
    )
    .bind(key_number)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    (table, local, graph)
}

// ---- reads ---------------------------------------------------------------------------------------

#[tokio::test]
async fn a_shared_meeting_is_read_from_the_target_and_stays_home_in_its_own_project() {
    let t = shared().await;
    let tom = member(&t.f, TOM, &[t.beta]);
    assert_eq!(
        titles(&t.f, &tom, "beta").await,
        ["Alpha sync", "Beta sync"]
    );
    let detail = t.f.svc.get(&tom, "M-1").await.unwrap();
    assert_eq!(detail.row.title, "Alpha sync");
    // The home chip stays the meeting's project; the target is listed as shared.
    assert_eq!(detail.row.project.as_ref().unwrap().slug, "alpha");
    assert_eq!(detail.row.shared_projects.len(), 1);
    assert_eq!(detail.row.shared_projects[0].slug, "beta");
    // The home project's list is unchanged.
    let zoe = member(&t.f, ZOE, &[t.alpha]);
    assert_eq!(titles(&t.f, &zoe, "alpha").await, ["Alpha sync"]);
    let own = t.f.svc.get(&zoe, "M-1").await.unwrap();
    assert!(own.row.shared_projects.is_empty(), "zoe is not in beta");
    // The other project's meeting is not shared the other way round.
    assert_eq!(
        t.f.svc.get(&zoe, "M-2").await.unwrap_err(),
        MeetingsError::NotFound
    );
    // A reader of the target only does not read the home project's list.
    assert_eq!(
        t.f.svc.list(&tom, list("alpha")).await.unwrap_err(),
        MeetingsError::NotFound
    );
    // The three copies agree.
    let (table, local, graph) = shares_of(&t.f, 1).await;
    assert_eq!(table, vec![t.beta]);
    assert_eq!(local, table);
    assert_eq!(graph, table);
}

#[tokio::test]
async fn an_unshare_removes_the_access_at_once() {
    let t = shared().await;
    let tom = member(&t.f, TOM, &[t.beta]);
    assert!(t.f.svc.get(&tom, "M-1").await.is_ok());
    let sam = member(&t.f, SAM, &[t.alpha, t.beta]);
    let done = t.f.svc.unshare(&sam, "M-1", "beta").await.unwrap();
    assert!(done.changed && done.shared_projects.is_empty());
    assert_eq!(
        t.f.svc.get(&tom, "M-1").await.unwrap_err(),
        MeetingsError::NotFound
    );
    assert_eq!(titles(&t.f, &tom, "beta").await, ["Beta sync"]);
    let (table, local, graph) = shares_of(&t.f, 1).await;
    assert!(table.is_empty() && local.is_empty() && graph.is_empty());
}

#[tokio::test]
async fn meetings_off_in_the_target_hides_a_shared_meeting_there() {
    let t = shared().await;
    let sam = who(
        &t.f,
        SAM,
        Role::Member,
        ProjectSet::list([t.alpha, t.beta]),
        &[("meetings", t.beta)],
    );
    // Sam still reads it through its home project.
    assert!(t.f.svc.get(&sam, "M-1").await.is_ok());
    // A person in beta and another project, with Meetings off in beta, does not read it there.
    let other = project(&t.f, "gamma", false).await;
    let tom = who(
        &t.f,
        TOM,
        Role::Member,
        ProjectSet::list([t.beta, other]),
        &[("meetings", t.beta)],
    );
    assert_eq!(
        t.f.svc.get(&tom, "M-1").await.unwrap_err(),
        MeetingsError::NotFound
    );
    // Whose only project has Meetings off gets the gate everywhere.
    let only = who(
        &t.f,
        TOM,
        Role::Member,
        ProjectSet::list([t.beta]),
        &[("meetings", t.beta)],
    );
    assert_eq!(
        t.f.svc.get(&only, "M-1").await.unwrap_err(),
        MeetingsError::ProjectModuleDisabled
    );
}

#[tokio::test]
async fn a_workspace_admin_reads_a_shared_meeting_in_the_target() {
    let t = shared().await;
    let maya = who(&t.f, 4, Role::Admin, ProjectSet::All, &[]);
    assert_eq!(
        titles(&t.f, &maya, "beta").await,
        ["Alpha sync", "Beta sync"]
    );
}

// ---- who may share, and the refusals ----------------------------------------------------------------

#[tokio::test]
async fn sharing_is_refused_for_restricted_module_off_home_and_strangers() {
    let t = two().await;
    let sam = member(&t.f, SAM, &[t.alpha, t.beta]);
    // The target is the meeting's own project.
    assert_eq!(
        t.f.svc.share(&sam, "M-1", "alpha").await.unwrap_err(),
        MeetingsError::ShareHome
    );
    // Meetings is off in the target.
    let off = who(
        &t.f,
        SAM,
        Role::Member,
        ProjectSet::list([t.alpha, t.beta]),
        &[("meetings", t.beta)],
    );
    assert_eq!(
        t.f.svc.share(&off, "M-1", "beta").await.unwrap_err(),
        MeetingsError::ShareModuleOff
    );
    // A person who is not in the target gets the not-found of an unknown project.
    let zoe = member(&t.f, ZOE, &[t.alpha]);
    assert_eq!(
        t.f.svc.share(&zoe, "M-1", "beta").await.unwrap_err(),
        MeetingsError::NotFound
    );
    assert_eq!(
        t.f.svc.share(&zoe, "M-1", "nowhere").await.unwrap_err(),
        MeetingsError::NotFound
    );
    // A restricted meeting is never shared.
    sqlx::query(
        "UPDATE meetings.meeting SET visibility = 'restricted', acl_principals = ARRAY[$1::uuid] \
         WHERE number = 1",
    )
    .bind(user(SAM).as_uuid())
    .execute(t.f.test.admin())
    .await
    .unwrap();
    assert_eq!(
        t.f.svc.share(&sam, "M-1", "beta").await.unwrap_err(),
        MeetingsError::ShareRestricted
    );
    assert_eq!(
        count(&t.f, "SELECT count(*) FROM meetings.meeting_project").await,
        0
    );
}

#[tokio::test]
async fn an_archived_target_is_refused() {
    let t = two().await;
    let gone = project(&t.f, "gamma", true).await;
    let sam = member(&t.f, SAM, &[t.alpha, gone]);
    assert_eq!(
        t.f.svc.share(&sam, "M-1", "gamma").await.unwrap_err(),
        MeetingsError::ProjectArchived
    );
}

/// The target is archived between the lookup and the insert; the share is refused.
#[tokio::test]
async fn a_target_archived_after_the_lookup_is_refused_in_the_share_transaction() {
    let t = two().await;
    let sam = member(&t.f, SAM, &[t.alpha, t.beta]);
    // The first lookup (the eligibility check) sees it active; the next one sees it archived.
    t.f.projects.archive_after(t.beta, 1);
    assert_eq!(
        t.f.svc.share(&sam, "M-1", "beta").await.unwrap_err(),
        MeetingsError::ProjectArchived
    );
    assert_eq!(
        count(&t.f, "SELECT count(*) FROM meetings.meeting_project").await,
        0
    );
    let (table, local, graph) = shares_of(&t.f, 1).await;
    assert!(table.is_empty() && local.is_empty() && graph.is_empty());
}

/// The repair drops a share into a project that is archived whatever happened to the
/// archive event.
#[tokio::test]
async fn the_sync_job_drops_shares_into_archived_projects() {
    let t = shared().await;
    t.f.projects.archive_after(t.beta, 0);
    t.f.enqueue(SHARED_PROJECTS_SYNC_KIND, json!({})).await;
    t.f.drain_jobs_now().await;
    let (table, local, graph) = shares_of(&t.f, 1).await;
    assert!(table.is_empty(), "{table:?}");
    assert!(local.is_empty() && graph.is_empty());
    let tom = member(&t.f, TOM, &[t.beta]);
    assert_eq!(
        t.f.svc.get(&tom, "M-1").await.unwrap_err(),
        MeetingsError::NotFound
    );
}

#[tokio::test]
async fn a_reader_through_the_share_cannot_share_it_on_and_a_guest_cannot_either() {
    let t = shared().await;
    let gamma = project(&t.f, "gamma", false).await;
    // Tom reads M-1 through beta only; he has no write right on the home project.
    let tom = member(&t.f, TOM, &[t.beta, gamma]);
    assert_eq!(
        t.f.svc.share(&tom, "M-1", "gamma").await.unwrap_err(),
        MeetingsError::NotFound
    );
    let guest = who(
        &t.f,
        5,
        Role::Guest,
        ProjectSet::list([t.alpha, gamma]),
        &[],
    );
    assert!(t.f.svc.share(&guest, "M-1", "gamma").await.is_err());
    assert_eq!(
        count(&t.f, "SELECT count(*) FROM meetings.meeting_project").await,
        1
    );
}

#[tokio::test]
async fn an_admin_of_the_target_may_take_the_share_away_but_a_member_may_not() {
    let t = shared().await;
    let tom = member(&t.f, TOM, &[t.beta]);
    assert_eq!(
        t.f.svc.unshare(&tom, "M-1", "beta").await.unwrap_err(),
        MeetingsError::NotFound
    );
    t.f.projects.admin_of(user(TOM).as_uuid(), t.beta);
    let done = t.f.svc.unshare(&tom, "M-1", "beta").await.unwrap();
    assert!(done.changed);
    assert_eq!(
        t.f.svc.get(&tom, "M-1").await.unwrap_err(),
        MeetingsError::NotFound
    );
}

/// The token's write scope is a ceiling the admin exception does not lift.
fn with_scopes(cx: &Ctx, scopes: &[&str]) -> Ctx {
    use wrapt_core::principal::{Scope, ScopeSet};
    let set: ScopeSet = scopes.iter().map(|s| s.parse::<Scope>().unwrap()).collect();
    let principal = cx.principal().clone().with_scopes(set);
    Ctx::builder(cx.actor().clone(), principal, cx.clock().clone())
        .build()
        .unwrap()
}

#[tokio::test]
async fn an_admin_with_a_read_only_token_cannot_unshare() {
    let t = shared().await;
    // A workspace admin with a read-only token.
    let maya = who(&t.f, 4, Role::Admin, ProjectSet::All, &[]);
    let read_only = with_scopes(&maya, &["meetings:read"]);
    assert_eq!(
        t.f.svc
            .unshare(&read_only, "M-1", "beta")
            .await
            .unwrap_err(),
        MeetingsError::Forbidden
    );
    // A target-project admin with a read-only token.
    t.f.projects.admin_of(user(TOM).as_uuid(), t.beta);
    let tom = member(&t.f, TOM, &[t.beta]);
    let tom_ro = with_scopes(&tom, &["meetings:read"]);
    assert_eq!(
        t.f.svc.unshare(&tom_ro, "M-1", "beta").await.unwrap_err(),
        MeetingsError::Forbidden
    );
    assert_eq!(
        count(&t.f, "SELECT count(*) FROM meetings.meeting_project").await,
        1
    );
    // With the write scope the target admin may.
    let tom_rw = with_scopes(&tom, &["meetings:write"]);
    assert!(
        t.f.svc
            .unshare(&tom_rw, "M-1", "beta")
            .await
            .unwrap()
            .changed
    );
}

#[tokio::test]
async fn sharing_twice_changes_nothing_and_writes_one_audit_row_and_one_event() {
    let t = shared().await;
    let sam = member(&t.f, SAM, &[t.alpha, t.beta]);
    let version = t.f.svc.get(&sam, "M-1").await.unwrap().row.version;
    let again = t.f.svc.share(&sam, "M-1", "beta").await.unwrap();
    assert!(!again.changed);
    assert_eq!(again.version, version);
    assert_eq!(again.shared_projects.len(), 1);
    assert_eq!(
        count(
            &t.f,
            "SELECT count(*) FROM audit.entry WHERE action = 'meetings.shared'"
        )
        .await,
        1
    );
    // Unsharing a project that is not shared is a no-op too.
    let none = t.f.svc.unshare(&sam, "M-1", "beta").await.unwrap();
    assert!(none.changed);
    let again = t.f.svc.unshare(&sam, "M-1", "beta").await.unwrap();
    assert!(!again.changed);
    assert_eq!(
        count(
            &t.f,
            "SELECT count(*) FROM audit.entry WHERE action = 'meetings.unshared'"
        )
        .await,
        1
    );
    let details: Value =
        sqlx::query_scalar("SELECT details FROM audit.entry WHERE action = 'meetings.shared'")
            .fetch_one(t.f.test.admin())
            .await
            .unwrap();
    assert_eq!(details["project"], "beta");
}

#[tokio::test]
async fn the_change_event_carries_the_shared_projects() {
    let t = shared().await;
    let acls: Vec<Value> = sqlx::query_scalar(
        "SELECT acl FROM events.outbox WHERE type = 'meetings.meeting.updated' \
         AND payload->'fields' ? 'shared_projects' ORDER BY id",
    )
    .fetch_all(t.f.test.admin())
    .await
    .unwrap();
    assert_eq!(acls.len(), 1);
    assert_eq!(acls[0]["project_id"], t.alpha.to_string());
    assert_eq!(acls[0]["shared_projects"], json!([t.beta.to_string()]));
    // The unshare writes an event with no shared projects, and the graph notice for realtime.
    let sam = member(&t.f, SAM, &[t.alpha, t.beta]);
    t.f.svc.unshare(&sam, "M-1", "beta").await.unwrap();
    let last: Value = sqlx::query_scalar(
        "SELECT acl FROM events.outbox WHERE type = 'meetings.meeting.updated' \
         AND payload->'fields' ? 'shared_projects' ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(t.f.test.admin())
    .await
    .unwrap();
    assert!(last.get("shared_projects").is_none());
    assert!(
        count(
            &t.f,
            "SELECT count(*) FROM events.outbox WHERE type = 'graph.entity.acl_changed'"
        )
        .await
            >= 2
    );
}

#[tokio::test]
async fn isolation_off_accepts_a_share_and_reads_stay_as_they_were() {
    let t = two().await;
    t.f.projects.isolation(false);
    let cx = t.f.session(SAM, Role::Member);
    let done = t.f.svc.share(&cx, "M-1", "beta").await.unwrap();
    assert!(done.changed);
    let page = t.f.svc.list(&cx, ListMeetings::default()).await.unwrap();
    assert_eq!(page.items.len(), 2);
    assert!(page.items.iter().all(|m| m.shared_projects.is_empty()));
    let json = serde_json::to_value(&page.items[0]).unwrap();
    assert!(json.get("shared_projects").is_none());
}

// ---- restricted, archive, sync ------------------------------------------------------------------------

#[tokio::test]
async fn a_shared_meeting_that_becomes_private_is_unshared_everywhere() {
    let t = shared().await;
    sqlx::query("UPDATE meetings.meeting SET owner_user_id = $1 WHERE number = 1")
        .bind(user(SAM).as_uuid())
        .execute(t.f.test.admin())
        .await
        .unwrap();
    let sam = member(&t.f, SAM, &[t.alpha, t.beta]);
    t.f.svc
        .update_meeting(
            &sam,
            "M-1",
            PatchMeeting {
                visibility: Some(MeetingVisibility::Private),
                ..PatchMeeting::default()
            },
            None,
        )
        .await
        .unwrap();
    let (table, local, graph) = shares_of(&t.f, 1).await;
    assert!(table.is_empty() && local.is_empty() && graph.is_empty());
    let tom = member(&t.f, TOM, &[t.beta]);
    assert_eq!(
        t.f.svc.get(&tom, "M-1").await.unwrap_err(),
        MeetingsError::NotFound
    );
}

async fn emit_archived(f: &Fx, project: Uuid, archived: bool) {
    // The registry's role writes the event in production; this fixture database gives it no
    // outbox grant of its own.
    for grant in [
        "GRANT USAGE ON SCHEMA events TO harness_projects",
        "GRANT INSERT ON events.outbox TO harness_projects",
    ] {
        sqlx::query(grant).execute(f.test.admin()).await.unwrap();
    }
    let cx = Ctx::system("meetings.tests", f.clock.clone());
    let mut tx = wrapt_db::Tx::begin(&f.deps.db, wrapt_db::Schema::new("projects"), &cx)
        .await
        .unwrap();
    let subject = Subject {
        reference: format!("projects:{project}").parse().unwrap(),
        id: project,
        version: None,
    };
    let payload = ProjectArchivedV1 {
        project_id: project,
        slug: "beta".to_owned(),
        archived,
    };
    f.events
        .emit(
            &mut tx,
            EventDraft::new(
                PROJECT_ARCHIVED,
                subject,
                &payload,
                wrapt_events::AclSnapshot::org(),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    f.drain_events().await;
}

#[tokio::test]
async fn archiving_the_target_revokes_its_shares_and_a_restore_does_not_bring_them_back() {
    let t = shared().await;
    let other = project(&t.f, "gamma", false).await;
    let sam = member(&t.f, SAM, &[t.alpha, t.beta, other]);
    t.f.svc.share(&sam, "M-1", "gamma").await.unwrap();
    let _ = Emitter::Module;
    emit_archived(&t.f, t.beta, true).await;
    let (table, local, graph) = shares_of(&t.f, 1).await;
    assert_eq!(table, vec![other], "only the archived project's share goes");
    assert_eq!(local, table);
    assert_eq!(graph, table);
    let tom = member(&t.f, TOM, &[t.beta]);
    assert_eq!(
        t.f.svc.get(&tom, "M-1").await.unwrap_err(),
        MeetingsError::NotFound
    );
    // Restored: nothing comes back by itself.
    emit_archived(&t.f, t.beta, false).await;
    let (table, _, _) = shares_of(&t.f, 1).await;
    assert_eq!(table, vec![other]);
    assert_eq!(PROJECT_ARCHIVED_CONSUMER, "meetings.project_archived");
}

/// A meeting already merged (before the merge cleared its shares) keeps a graph array
/// the graph refuses to change; archiving its last shared project still clears all three copies
/// and the repair has nothing left to do.
#[tokio::test]
async fn archiving_the_last_target_clears_a_merged_meetings_graph_array_and_the_repair_converges() {
    let t = shared().await;
    sqlx::query(
        "UPDATE graph.entity SET state = 'merged', \
         merged_into = (SELECT id FROM meetings.meeting WHERE number = 2) \
         WHERE id = (SELECT id FROM meetings.meeting WHERE number = 1)",
    )
    .execute(t.f.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "UPDATE meetings.meeting SET merged_into = (SELECT id FROM meetings.meeting WHERE number = 2) \
         WHERE number = 1",
    )
    .execute(t.f.test.admin())
    .await
    .unwrap();
    emit_archived(&t.f, t.beta, true).await;
    let (table, local, graph) = shares_of(&t.f, 1).await;
    assert!(table.is_empty() && local.is_empty(), "{table:?} {local:?}");
    assert!(
        graph.is_empty(),
        "the graph array stayed populated: {graph:?}"
    );
    // The repair finds nothing drifted.
    t.f.enqueue(SHARED_PROJECTS_SYNC_KIND, json!({})).await;
    t.f.drain_jobs_now().await;
    let drifted = count(
        &t.f,
        "SELECT count(*) FROM meetings.meeting m WHERE \
         (SELECT e.shared_project_ids FROM graph.entity e WHERE e.id = m.id) <> '{}'::uuid[]",
    )
    .await;
    assert_eq!(drifted, 0);
}

#[tokio::test]
async fn the_sync_job_repairs_a_drifted_local_and_graph_array() {
    let t = shared().await;
    sqlx::query("UPDATE meetings.meeting SET shared_project_ids = '{}' WHERE number = 1")
        .execute(t.f.test.admin())
        .await
        .unwrap();
    sqlx::query(
        "UPDATE graph.entity SET shared_project_ids = ARRAY[gen_random_uuid()] \
         WHERE id = (SELECT id FROM meetings.meeting WHERE number = 1)",
    )
    .execute(t.f.test.admin())
    .await
    .unwrap();
    // The share rows of a project that no longer exists in the table-driven truth stay; a row
    // for a meeting with no share but an array is cleared.
    sqlx::query("UPDATE meetings.meeting SET shared_project_ids = ARRAY[gen_random_uuid()] WHERE number = 2")
        .execute(t.f.test.admin())
        .await
        .unwrap();
    t.f.enqueue(SHARED_PROJECTS_SYNC_KIND, json!({})).await;
    t.f.drain_jobs_now().await;
    for number in [1, 2] {
        let (table, local, graph) = shares_of(&t.f, number).await;
        assert_eq!(local, table, "M-{number}");
        assert_eq!(graph, table, "M-{number}");
    }
    // A second run finds nothing to do.
    let before = count(
        &t.f,
        "SELECT count(*) FROM events.outbox WHERE type = 'graph.entity.acl_changed'",
    )
    .await;
    t.f.enqueue(SHARED_PROJECTS_SYNC_KIND, json!({})).await;
    t.f.drain_jobs_now().await;
    let after = count(
        &t.f,
        "SELECT count(*) FROM events.outbox WHERE type = 'graph.entity.acl_changed'",
    )
    .await;
    assert_eq!(before, after);
}

// ---- delete -------------------------------------------------------------------------------------------

#[tokio::test]
async fn deleting_a_meeting_removes_its_shares() {
    let t = shared().await;
    sqlx::query("UPDATE meetings.meeting SET owner_user_id = $1 WHERE number = 1")
        .bind(user(SAM).as_uuid())
        .execute(t.f.test.admin())
        .await
        .unwrap();
    let sam = member(&t.f, SAM, &[t.alpha, t.beta]);
    let v = t.f.svc.get(&sam, "M-1").await.unwrap().row.version;
    t.f.svc.delete(&sam, "M-1", Some(v)).await.unwrap();
    assert_eq!(
        count(&t.f, "SELECT count(*) FROM meetings.meeting_project").await,
        0
    );
    let tom = member(&t.f, TOM, &[t.beta]);
    assert_eq!(
        t.f.svc.get(&tom, "M-1").await.unwrap_err(),
        MeetingsError::NotFound
    );
}

// ---- CRM-derived fields -------------------------------------------------------------------------------

async fn with_crm(t: &Two) {
    let id: Uuid = sqlx::query_scalar("SELECT id FROM meetings.meeting WHERE number = 1")
        .fetch_one(t.f.test.admin())
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO meetings.meeting_company (meeting_id, company_ref, company_name, relationship, is_primary) \
         VALUES ($1, 'C-7', 'Acme Fictional', 'customer', true)",
    )
    .bind(id)
    .execute(t.f.test.admin())
    .await
    .unwrap();
    t.f.add_participant(id, "Pat Outsider", "pat@acme.example", None, false)
        .await;
    sqlx::query(
        "UPDATE meetings.participant SET person_ref = 'P-9', person_name = 'Pat Outsider (CRM)' \
         WHERE meeting_id = $1",
    )
    .bind(id)
    .execute(t.f.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn a_reader_through_the_share_gets_no_crm_derived_fields() {
    let t = shared().await;
    with_crm(&t).await;
    let sam = member(&t.f, SAM, &[t.alpha, t.beta]);
    let home = t.f.svc.get(&sam, "M-1").await.unwrap();
    assert_eq!(home.companies.len(), 1, "the home project sees the company");
    assert!(home.people.iter().any(|p| p.person.is_some()));
    // Sam also reads it through its home project in the list.
    let page = t.f.svc.list(&sam, list("alpha")).await.unwrap();
    assert_eq!(page.items[0].companies, ["Acme Fictional"]);

    let tom = member(&t.f, TOM, &[t.beta]);
    let detail = t.f.svc.get(&tom, "M-1").await.unwrap();
    let text = serde_json::to_string(&detail).unwrap();
    assert!(detail.companies.is_empty() && detail.crm_suggestions.is_empty());
    assert!(detail.people.iter().all(|p| p.person.is_none()));
    for needle in ["Acme Fictional", "C-7", "P-9", "(CRM)"] {
        assert!(!text.contains(needle), "{needle} leaked: {text}");
    }
    let page = t.f.svc.list(&tom, list("beta")).await.unwrap();
    let text = serde_json::to_string(&page).unwrap();
    assert!(!text.contains("Acme Fictional"), "{text}");
    assert!(page.items.iter().all(|m| m.companies.is_empty()));
    let _ = user(TOM);
}

// ---- company filter (PJ4S follow-up, decision 3) ------------------------------------------------------

fn by_company(project: Option<&str>) -> ListMeetings {
    ListMeetings {
        project: project.map(str::to_owned),
        company: Some("C-7".to_owned()),
        ..ListMeetings::default()
    }
}

async fn keys_by_company(f: &Fx, cx: &Ctx, project: Option<&str>) -> Vec<String> {
    f.svc
        .list(cx, by_company(project))
        .await
        .unwrap()
        .items
        .into_iter()
        .map(|m| m.key)
        .collect()
}

#[tokio::test]
async fn the_company_filter_does_not_reveal_the_home_crm_data_to_a_share_only_reader() {
    let t = shared().await;
    with_crm(&t).await;
    let tom = member(&t.f, TOM, &[t.beta]);
    assert!(keys_by_company(&t.f, &tom, Some("beta")).await.is_empty());
    assert!(keys_by_company(&t.f, &tom, Some("all")).await.is_empty());
    // Without the filter the shared meeting is still listed, without companies.
    let page = t.f.svc.list(&tom, list("beta")).await.unwrap();
    let alpha = page.items.iter().find(|m| m.key == "M-1").unwrap();
    assert!(alpha.companies.is_empty());
    // The home project's members filter normally.
    let sam = member(&t.f, SAM, &[t.alpha, t.beta]);
    assert_eq!(keys_by_company(&t.f, &sam, Some("beta")).await, ["M-1"]);
    let zoe = member(&t.f, ZOE, &[t.alpha]);
    assert_eq!(keys_by_company(&t.f, &zoe, Some("alpha")).await, ["M-1"]);
}

#[tokio::test]
async fn the_company_filter_treats_meetings_off_in_the_home_as_share_only() {
    let t = shared().await;
    with_crm(&t).await;
    // Reads alpha and beta, Meetings is off in alpha (the home): share-only for M-1.
    let off = who(
        &t.f,
        TOM,
        Role::Member,
        ProjectSet::list([t.alpha, t.beta]),
        &[("meetings", t.alpha)],
    );
    assert!(keys_by_company(&t.f, &off, Some("beta")).await.is_empty());
    assert!(keys_by_company(&t.f, &off, Some("all")).await.is_empty());
}

#[tokio::test]
async fn the_company_filter_is_unchanged_for_all_and_unscoped_readers() {
    let t = shared().await;
    with_crm(&t).await;
    let maya = who(&t.f, 4, Role::Admin, ProjectSet::All, &[]);
    assert_eq!(keys_by_company(&t.f, &maya, Some("beta")).await, ["M-1"]);
    assert_eq!(keys_by_company(&t.f, &maya, Some("alpha")).await, ["M-1"]);
    let open = who(&t.f, 5, Role::Member, ProjectSet::Unscoped, &[]);
    assert_eq!(keys_by_company(&t.f, &open, None).await, ["M-1"]);
}
