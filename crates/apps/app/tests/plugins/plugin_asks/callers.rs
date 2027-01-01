//! Whom a program can speak for, and what it gets by naming somebody.

use serde_json::{Value, json};
use wrapt_core::principal::{Scope, ScopeSet};
use wrapt_plugin_link::{Caller, Sealer};

use super::world::{ALL, Program, Who, World};
use crate::support::{MAYA, TOM};

fn stored(actor: &Value) -> Value {
    json!({"stored": {"actor": actor, "correlation_id": null}})
}

async fn named(program: &Program, actor: Value) -> String {
    let (status, found) = program
        .ask(Who::Itself, "actor/resolve", stored(&actor))
        .await;
    assert_eq!(status, 200, "{found}");
    found["active"].as_str().unwrap().to_owned()
}

/// The worst a program can do with the names it knows: it names an administrator who never asked
/// it for anything.
#[tokio::test]
async fn an_administrator_who_is_only_named_opens_nothing_new() {
    let w = World::new().await;
    let program = Program::new(&w.api, ALL, &[]);
    let (note, task) = (
        w.note("Plans", "here").await,
        w.task("There", "there").await,
    );
    w.file("notes", "note", (&note.0, note.1), "note.pdf").await;
    sqlx::query("UPDATE graph.entity SET data_class = 'crm.pii' WHERE id = $1")
        .bind(task.1)
        .execute(w.api.t.test.admin())
        .await
        .unwrap();
    w.grant(MAYA, "crm.pii").await;
    let text = named(&program, json!({"type": "user", "user_id": MAYA})).await;
    assert!(program.opened(&text).asked_at.is_none());

    // A module without a permission, and a data class that was not accepted.
    let refs = json!({"refs": [note.0, task.0]});
    let found = program.ok(Who::Text(&text), "records/resolve", refs).await;
    assert!(found[0]["title"].is_null() && found[1]["title"].is_null());
    let of = json!({"owner_ref": note.0});
    let error = program.error(Who::Text(&text), "files/list_for_owner", of);
    assert!(!error.await.contains("note.pdf"));
    // A project the plugin has nothing to do with.
    let find = json!({"key": "without"});
    let found = program.ok(Who::Text(&text), "projects/find", find).await;
    assert!(found.is_null(), "{found}");
    // Nothing happens without a person who agrees, and it does not look like Maya's own.
    let (here, _) = w.task("Here", "here").await;
    let draft = json!({
        "kind": "tasks.update", "target_ref": here, "idempotency_key": "x",
        "payload": {"base_version": 1, "patch": {"title": "Another title"}},
    });
    let made = program.ok(Who::Text(&text), "proposals/gate", json!({"draft": draft}));
    let made = made.await;
    assert!(made["proposed"].is_string(), "{made}");
    let by = "SELECT count(*) FROM shell.proposal WHERE proposer->>'type' = 'user'";
    assert_eq!(w.count(by).await, 0);
}

/// `system` may do everything in Wrapt. A program gets that caller for the jobs Wrapt starts.
#[tokio::test]
async fn a_plugin_is_never_the_platform() {
    let w = World::new().await;
    let program = Program::new(&w.api, ALL, &[]);
    let note = w.note("Plans", "here").await;
    let system = wrapt_core::principal::SYSTEM_USER_ID;
    for actor in [
        json!({"type": "system", "user_id": system, "component": "jobs"}),
        json!({"type": "integration", "user_id": system, "integration": "github"}),
    ] {
        let text = named(&program, actor.clone()).await;
        for who in [Who::Itself, Who::Text(&text)] {
            let refs = json!({"refs": [note.0]});
            let found = program.ok(who, "records/resolve", refs).await;
            assert!(found[0]["title"].is_null(), "{actor}: {found}");
        }
        let find = json!({"key": "without"});
        let found = program.ok(Who::Text(&text), "projects/find", find).await;
        assert!(found.is_null(), "{actor}: {found}");
    }
}

/// Otherwise one request would let a program speak for that person for ever.
#[tokio::test]
async fn whoever_asked_counts_as_named_after_ten_minutes() {
    let w = World::new().await;
    let program = Program::new(&w.api, ALL, &[]);
    let note = w.note("Plans", "here").await;
    let tom = w.cx(TOM).await;
    let refs = json!({"refs": [note.0]});
    let mut text = program.sealed(&tom, true);
    let title = async |text: &str| {
        let found = program.ok(Who::Text(text), "records/resolve", refs.clone());
        found.await[0]["title"].clone()
    };
    assert_eq!(title(&text).await, "Plans");
    for _ in 0..2 {
        w.api.t.clock.advance(jiff::SignedDuration::from_secs(295));
        let refused = program.refused(Who::Text(&text), "records/resolve", refs.clone());
        assert_eq!(refused.await.0, 401, "an old text");
        let again = json!({"again": text});
        let (_, found) = program.ask(Who::Itself, "actor/resolve", again).await;
        found["active"].as_str().unwrap().clone_into(&mut text);
        assert_eq!(title(&text).await, "Plans");
    }
    w.api.t.clock.advance(jiff::SignedDuration::from_secs(20));
    assert!(title(&text).await.is_null());
}

#[tokio::test]
async fn nobody_gets_more_through_a_plugin_than_they_hold() {
    let w = World::new().await;
    let program = Program::new(&w.api, ALL, &["crm.pii"]);
    w.grant(TOM, "crm.pii").await;
    let (task, id) = w.task("Here", "here").await;
    sqlx::query("UPDATE graph.entity SET data_class = 'crm.pii' WHERE id = $1")
        .bind(id)
        .execute(w.api.t.test.admin())
        .await
        .unwrap();
    let title = async |cx: &wrapt_core::Ctx| {
        let refs = json!({"refs": [task]});
        let found = program.ok(Who::Asking(cx), "records/resolve", refs).await;
        found[0]["title"].clone()
    };
    assert_eq!(title(&w.cx(TOM).await).await, "Here");
    // A token without the data class does not get it from the plugin.
    let scopes = |names: &[&str]| -> ScopeSet {
        names.iter().map(|s| s.parse::<Scope>().unwrap()).collect()
    };
    let token = w.cx_with(TOM, |p| p.with_scopes(scopes(&["tasks:read"])));
    let token = token.await;
    assert!(title(&token).await.is_null());
    let both = w.cx_with(TOM, |p| {
        p.with_scopes(scopes(&["tasks:read", "dc:crm.pii"]))
    });
    let both = both.await;
    assert_eq!(title(&both).await, "Here");
    // And reading does not become writing.
    let draft = json!({
        "kind": "tasks.update", "target_ref": task, "idempotency_key": "x",
        "payload": {"base_version": 1, "patch": {"title": "Another title"}},
    });
    let error = program.error(
        Who::Asking(&both),
        "proposals/submit",
        json!({"draft": draft}),
    );
    let error = error.await;
    assert!(
        error.contains("orbidden") || error.contains("cope"),
        "{error}"
    );
    assert_eq!(w.count("SELECT count(*) FROM shell.proposal").await, 0);
}

#[tokio::test]
async fn a_caller_comes_from_wrapt_or_not_at_all() {
    let w = World::new().await;
    let program = Program::new(&w.api, ALL, &[]);
    let (tom, now) = (w.cx(TOM).await, w.api.t.app.platform.clock.now());
    let question = json!({"ids": []});
    let good = program.sealed(&tom, true);
    for text in [
        // The program's own seal, and one of another start.
        Sealer::new("tasks").seal(&Caller::of(&tom), now),
        format!("{good}x"),
        format!("x{good}"),
        "x".to_owned(),
    ] {
        let refused = program.refused(Who::Text(&text), "people/names", question.clone());
        assert_eq!(refused.await, (401, "caller_refused".to_owned()), "{text}");
        let again = json!({"again": text});
        let refused = program.refused(Who::Itself, "actor/resolve", again).await;
        assert_eq!(refused.0, 403);
    }
    // Who is gone cannot be named, and a text from before is not renewed.
    let identity = &w.api.t.app.platform.identity;
    let gone = wrapt_identity::UserStatus::Deactivated;
    let admin = crate::support::session_cx(&w.api.t, MAYA, wrapt_core::principal::Role::Admin, 0);
    identity.set_status(&admin, TOM, gone).await.unwrap();
    for question in [
        stored(&json!({"type": "user", "user_id": TOM})),
        json!({"again": good}),
    ] {
        let (status, found) = program.ask(Who::Itself, "actor/resolve", question).await;
        assert!(status == 200 && found["refused"].is_object(), "{found}");
    }
}
