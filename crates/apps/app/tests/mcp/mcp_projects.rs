//! Projects through the assembled gateway (ADR-0112, PJ1b plan decisions 5 to 7): `wrapt.whoami`
//! shows the caller's projects with isolation on and nothing with it off, a bound grant names its
//! project, the registry refuses agents, and the realtime `project:<slug>` topic is served by
//! the real registry. Needs `WRAPT_TEST_DATABASE_URL`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::{Value, json};
use support::mcp::{self, agent_in, call, ok_content, pat};
use support::{MAYA, TOM, TestApp, body_json, send};
use wrapt_projects_api::DEFAULT_PROJECT_ID;
use wrapt_settings::GuardedWrite;

const HOST: &str = "localhost:5173";
const SANDBOX_HOST: &str = "localhost:8081";

async fn force_isolation(t: &TestApp) {
    let platform = &t.app.platform;
    let cx = wrapt_core::Ctx::system("test", platform.clock.clone());
    platform
        .settings
        .write_guarded(
            &cx,
            GuardedWrite::for_key("projects.isolation").unwrap(),
            json!(true),
        )
        .await
        .unwrap();
    platform.identity.evict_cached_all();
}

struct World {
    t: TestApp,
    app: wrapt_http::HttpApp,
    sandbox: wrapt_http::HttpApp,
}

async fn world() -> World {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    support::grant_platform_roles(&test).await;
    let cfg = support::config(
        &test,
        &[("WRAPT__SERVER__SANDBOX_LISTEN", "127.0.0.1:8081")],
    );
    let t = support::build_on(test, cfg, wrapt_app::ProcessRole::Server, vec![]).await;
    support::load_fixture_people(&t).await;
    let app = support::http_app(&t);
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    World { t, app, sandbox }
}

impl World {
    async fn whoami_pat(&self, token: &str) -> Value {
        let res = send(
            &self.app,
            call(HOST, Some(token), "wrapt_whoami", json!({})),
            None,
        )
        .await;
        body_json(res).await
    }

    async fn whoami_agent(&self, who: &mcp::AgentCreds) -> Value {
        let request = mcp::request(
            SANDBOX_HOST,
            Some(&who.token),
            Some(&who.sandbox),
            "tools/call",
            Some("wrapt_whoami"),
            json!({"name": "wrapt_whoami", "arguments": {}}),
        );
        body_json(send(&self.sandbox, request, None).await).await
    }
}

#[tokio::test]
async fn whoami_with_isolation_off_has_no_project_data() {
    let w = world().await;
    let token = pat(&w.t, TOM).await;
    let body = w.whoami_pat(&token).await;
    let me = ok_content(&body);
    assert!(
        me.get("projects").is_none() && me.get("modules_off").is_none(),
        "{me}"
    );
    // a bound grant still names nothing extra while the workspace is not isolated
    let who = agent_in(&w.t, TOM, "sb-fictional-1", Some(DEFAULT_PROJECT_ID)).await;
    let body = w.whoami_agent(&who).await;
    let me = ok_content(&body);
    assert!(me.get("projects").is_none(), "{me}");
}

#[tokio::test]
async fn whoami_with_isolation_on_shows_the_projects_and_the_grants_project() {
    let w = world().await;
    force_isolation(&w.t).await;
    let token = pat(&w.t, TOM).await;
    let body = w.whoami_pat(&token).await;
    let me = ok_content(&body);
    assert_eq!(me["projects"][0]["slug"], "default", "{me}");
    assert_eq!(me["projects"][0]["role"], "member");
    // a workspace admin reaches the project as admin
    let admin = pat(&w.t, MAYA).await;
    let body = w.whoami_pat(&admin).await;
    assert_eq!(ok_content(&body)["projects"][0]["role"], "admin");
    // a grant bound to Default names it and sees only it
    let who = agent_in(&w.t, TOM, "sb-fictional-1", Some(DEFAULT_PROJECT_ID)).await;
    let body = w.whoami_agent(&who).await;
    let me = ok_content(&body);
    assert_eq!(me["agent"]["project"], "default", "{me}");
    assert_eq!(me["projects"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn the_registry_still_refuses_agents() {
    use wrapt_core::actor::Actor;
    use wrapt_core::id::GrantId;
    use wrapt_core::principal::{AgentScope, Principal, PrincipalKind, Role};
    use wrapt_projects_api::{ProjectsError, ProjectsService};
    let w = world().await;
    force_isolation(&w.t).await;
    // an agent principal of a grant bound to Default, as identity builds it
    let scope = AgentScope::new(
        GrantId::new(),
        "TH-1".parse().unwrap(),
        "2099-01-01T00:00:00Z".parse().unwrap(),
    )
    .with_project(Some(DEFAULT_PROJECT_ID));
    let principal = Principal::new(TOM, Role::Member, PrincipalKind::Agent).with_agent(scope);
    let cx = wrapt_core::Ctx::builder(Actor::User { user_id: TOM }, principal, w.t.clock.clone())
        .build()
        .unwrap();
    let projects = &w.t.app.platform.projects;
    assert!(matches!(
        projects.list(&cx, false).await,
        Err(ProjectsError::AgentUnsupported)
    ));
    assert!(matches!(
        projects.resolve(&cx, "default").await,
        Err(ProjectsError::AgentUnsupported)
    ));
}
