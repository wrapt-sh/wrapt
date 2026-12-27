//! Re-pointing an entry at another address (OV3, T10): the fence, the checks that change
//! nothing, and what a success does.

use std::sync::Arc;

use super::local::{URL, local_rig};
use super::*;
use crate::instances::InstanceStore;
use crate::localserver::State;

const NEW: &str = "https://wrapt.example";

fn signouts(dir: &std::path::Path) -> String {
    std::fs::read_to_string(dir.join("signouts.json")).unwrap_or_default()
}

/// Records, at every notification of the observer, whether the entry has a token then (a
/// watcher starts exactly then).
fn watch(r: &Rig) -> Arc<Mutex<Vec<bool>>> {
    let seen: Arc<Mutex<Vec<bool>>> = Arc::default();
    let (s, tokens, id) = (Arc::clone(&seen), Arc::clone(&r.tokens), r.id.clone());
    r.shell.set_observer(Box::new(move |_| {
        s.lock()
            .unwrap()
            .push(matches!(tokens.get(&id), Ok(Some(_))));
    }));
    seen
}

fn origin_of(r: &Rig) -> String {
    r.shell.instances()[0].origin.as_str().to_owned()
}

// --- the fence ---

#[tokio::test]
async fn an_exchange_begun_before_the_repoint_and_completed_after_stores_no_token_and_starts_no_watcher()
 {
    let r = rig();
    let seen = watch(&r);
    r.shell.open_instance(&r.id, None).await.unwrap();
    let state = last_state(&r.host);
    let gate = r.api.gate_exchange();
    let link = auth_link(&state);
    let (redeemed, repointed) = tokio::join!(r.shell.handle_deep_link(&link), async {
        until(|| r.api.exchanges().len() == 1).await;
        let done = r.shell.repoint_instance(&r.id, NEW).await;
        // The answer of the old origin only now arrives: after the re-point finished.
        gate.store(true, Ordering::SeqCst);
        done
    });
    repointed.unwrap();
    assert!(redeemed.is_none(), "the old exchange is dropped");
    assert!(r.tokens.get(&r.id).unwrap().is_none(), "no token is stored");
    assert!(r.host.evals().is_empty(), "no session reaches a window");
    assert!(
        seen.lock().unwrap().iter().all(|has_token| !has_token),
        "no watcher starts with a token"
    );
    assert_eq!(origin_of(&r), NEW);
}

#[tokio::test]
async fn an_open_during_the_repoint_waits_for_it_and_never_loads_the_old_address() {
    let r = rig();
    r.tokens.set(&r.id, &Secret::new("pat-1".into())).unwrap();
    let gate = r.api.gate_revoke();
    let (repointed, opened, ()) = tokio::join!(
        r.shell.repoint_instance(&r.id, NEW),
        r.shell.open_instance(&r.id, None),
        async {
            until(|| r.api.revokes().len() == 1).await;
            for _ in 0..100 {
                tokio::task::yield_now().await;
            }
            assert!(r.host.shown().is_empty(), "the open waits for the lock");
            gate.store(true, Ordering::SeqCst);
        }
    );
    repointed.unwrap();
    assert!(opened.is_ok());
    assert!(
        r.host
            .shown()
            .iter()
            .all(|(_, url)| !url.starts_with("https://work.example")),
        "{:?}",
        r.host.shown()
    );
}

// --- what changes nothing ---

async fn assert_untouched(r: &Rig) {
    assert_eq!(origin_of(r), "https://work.example");
    assert_eq!(
        r.tokens.get(&r.id).unwrap().unwrap().expose(),
        "pat-1",
        "the token stays"
    );
    assert!(r.api.revokes().is_empty());
    assert!(
        r.host.events().is_empty(),
        "no window closed, no store cleared"
    );
    assert!(signouts(r.dir.path()).is_empty() || !signouts(r.dir.path()).contains(&r.id));
}

#[tokio::test]
async fn a_failed_version_check_changes_nothing() {
    for (failure, text) in [
        (ApiError::Network, "Wrapt does not answer at this address."),
        (
            ApiError::Malformed,
            "Wrapt does not answer at this address.",
        ),
        (
            ApiError::Status(404),
            "Wrapt does not answer at this address.",
        ),
    ] {
        let r = rig();
        r.tokens.set(&r.id, &Secret::new("pat-1".into())).unwrap();
        r.api.set_version_error(failure);
        let err = r.shell.repoint_instance(&r.id, NEW).await.unwrap_err();
        assert_eq!(err.to_string(), text);
        assert_untouched(&r).await;
    }
    // An instance that needs a newer app says so, and changes nothing either.
    let r = rig();
    r.tokens.set(&r.id, &Secret::new("pat-1".into())).unwrap();
    r.api.set_min("9.0.0");
    let err = r.shell.repoint_instance(&r.id, NEW).await.unwrap_err();
    assert!(matches!(err, ShellError::Api(_)));
    assert_untouched(&r).await;
}

#[tokio::test]
async fn an_address_another_entry_uses_is_refused_before_anything_is_asked() {
    let r = rig();
    r.tokens.set(&r.id, &Secret::new("pat-1".into())).unwrap();
    r.shell
        .add_instance("Other", "https://other.example")
        .await
        .unwrap();
    let calls = r.api.version_calls();
    for address in [
        "https://other.example",
        "other.example",
        "https://OTHER.example/",
    ] {
        let err = r.shell.repoint_instance(&r.id, address).await.unwrap_err();
        assert_eq!(err, ShellError::RepointDuplicate, "{address}");
        assert_eq!(err.to_string(), "Another entry already uses this address.");
    }
    assert_eq!(r.api.version_calls(), calls, "nothing was requested");
    assert_untouched(&r).await;
}

#[tokio::test]
async fn the_entrys_own_address_is_refused() {
    let r = rig();
    r.tokens.set(&r.id, &Secret::new("pat-1".into())).unwrap();
    let err = r
        .shell
        .repoint_instance(&r.id, "https://work.example/")
        .await
        .unwrap_err();
    assert_eq!(err, ShellError::RepointSame);
    assert_untouched(&r).await;
}

#[tokio::test]
async fn input_that_is_not_an_address_is_refused_like_a_join_address() {
    let r = rig();
    r.tokens.set(&r.id, &Secret::new("pat-1".into())).unwrap();
    for input in [
        "",
        "   ",
        "http://new.example",
        "https://new.example/path",
        "https://new.example/?q=1",
        "https://user:pw@new.example",
        "ftp://new.example",
        "https://new.example/invite#hrn_inv_example",
        "two words",
    ] {
        let err = r.shell.repoint_instance(&r.id, input).await.unwrap_err();
        assert_eq!(err, ShellError::JoinInvalid, "{input:?}");
    }
    assert_eq!(r.api.version_calls(), 0);
    assert_untouched(&r).await;
    assert_eq!(
        r.shell.repoint_instance("nope", NEW).await,
        Err(ShellError::NotFound)
    );
}

// --- success ---

#[tokio::test]
async fn success_keeps_id_and_name_and_changes_the_origin() {
    let r = rig();
    r.tokens.set(&r.id, &Secret::new("pat-1".into())).unwrap();
    let before = r.shell.instances()[0].clone();
    let seen = watch(&r);
    let data = crate::instances::store_dir(r.dir.path(), &r.id);
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("Cookies"), b"old session").unwrap();
    let notified = r.dir.path().join("notified");
    std::fs::create_dir_all(&notified).unwrap();
    std::fs::write(notified.join(format!("{}.json", r.id)), b"{}").unwrap();

    // An address with a path-less trailing slash, upper case and a bare host work as in Join.
    r.shell
        .repoint_instance(&r.id, "  WRAPT.example/  ")
        .await
        .unwrap();

    let after = r.shell.instances();
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].id, before.id);
    assert_eq!(after[0].name, "Work");
    assert_eq!(after[0].origin.as_str(), NEW);
    assert_eq!(after[0].last_used, before.last_used);
    // Persisted.
    let reopened = InstanceStore::open(r.dir.path().join("instances.json")).unwrap();
    assert_eq!(reopened.get(&r.id).unwrap().origin.as_str(), NEW);
    // The token is revoked at the OLD origin, then gone.
    assert_eq!(
        r.api.revokes(),
        vec![("https://work.example".to_owned(), "pat-1".to_owned())]
    );
    assert!(r.tokens.get(&r.id).unwrap().is_none());
    assert!(!r.shell.list_instances()[0].signed_in);
    // The windows close, then the platform store goes, and the directory with it.
    assert_eq!(
        r.host.events(),
        vec![format!("close:{}", r.id), format!("clear:{}", r.id)]
    );
    assert!(!data.exists());
    assert!(
        !signouts(r.dir.path()).contains(&r.id),
        "the journal is done"
    );
    // The watcher restarts with no token; the notified set stays.
    assert!(!seen.lock().unwrap().is_empty(), "observers were told");
    assert!(seen.lock().unwrap().iter().all(|has_token| !has_token));
    assert!(notified.join(format!("{}.json", r.id)).is_file());
    assert_eq!(r.api.version_calls(), 1, "only the new address was asked");
}

#[tokio::test]
async fn a_revoke_failure_still_deletes_the_token() {
    for failure in [
        ApiError::Network,
        ApiError::Status(500),
        ApiError::Status(401),
    ] {
        let r = rig();
        r.tokens.set(&r.id, &Secret::new("pat-1".into())).unwrap();
        r.api.set_revoke(Err(failure));
        r.shell.repoint_instance(&r.id, NEW).await.unwrap();
        assert_eq!(r.api.revokes().len(), 1, "it was tried once");
        assert!(r.tokens.get(&r.id).unwrap().is_none());
        assert_eq!(origin_of(&r), NEW);
    }
}

#[tokio::test]
async fn an_entry_with_no_token_revokes_nothing() {
    let r = rig();
    r.shell.repoint_instance(&r.id, NEW).await.unwrap();
    assert!(r.api.revokes().is_empty());
    assert_eq!(origin_of(&r), NEW);
}

#[tokio::test]
async fn pending_sign_ins_of_the_entry_are_cancelled() {
    let r = rig();
    r.shell.start_sign_in(&r.id).await.unwrap();
    let state = last_state(&r.host);
    r.shell.repoint_instance(&r.id, NEW).await.unwrap();
    assert!(r.shell.handle_deep_link(&auth_link(&state)).await.is_none());
    assert!(
        r.api.exchanges().is_empty(),
        "the old sign-in is unknown now"
    );
    assert!(r.tokens.get(&r.id).unwrap().is_none());
}

#[tokio::test]
async fn a_cleanup_that_fails_is_retried_and_the_address_is_changed_meanwhile() {
    let r = rig();
    r.tokens.set(&r.id, &Secret::new("pat-1".into())).unwrap();
    r.host.set_fail_clear(true);
    let err = r.shell.repoint_instance(&r.id, NEW).await.unwrap_err();
    assert_eq!(err, ShellError::RepointCleanup);
    assert_eq!(origin_of(&r), NEW);
    assert!(
        signouts(r.dir.path()).contains(&r.id),
        "the journal keeps what is left"
    );
    r.host.set_fail_clear(false);
    r.shell.retry_removals().await;
    assert!(!signouts(r.dir.path()).contains(&r.id));
    assert!(r.tokens.get(&r.id).unwrap().is_none());
}

#[tokio::test]
async fn deep_links_resolve_to_the_new_host_and_not_to_the_old_one() {
    let r = rig();
    r.tokens.set(&r.id, &Secret::new("t".into())).unwrap();
    r.shell.repoint_instance(&r.id, NEW).await.unwrap();
    r.shell
        .handle_deep_link("workplace://wrapt.example/t/T-7")
        .await;
    assert_eq!(r.host.shown().len(), 1);
    assert_eq!(r.host.shown()[0].0, window_label(&r.id));
    assert_eq!(r.host.shown()[0].1, "https://wrapt.example/t/T-7");
    // The old host is not in the list any more: the join page offers it.
    r.shell
        .handle_deep_link("workplace://work.example/t/T-7")
        .await;
    assert_eq!(r.host.shown().len(), 1, "no window for the old host");
    assert_eq!(
        r.host.pages().last(),
        Some(&Page::Join {
            origin: Some(Origin::parse("https://work.example").unwrap())
        })
    );
}

#[tokio::test]
async fn a_sign_in_started_after_the_repoint_goes_to_the_new_address() {
    let r = rig();
    r.shell.repoint_instance(&r.id, NEW).await.unwrap();
    r.shell.start_sign_in(&r.id).await.unwrap();
    assert!(
        r.host
            .external()
            .last()
            .unwrap()
            .starts_with("https://wrapt.example/auth/desktop/authorize?")
    );
}

// --- the local entry ---

#[tokio::test]
async fn the_local_entry_loses_the_flag_and_its_server_keeps_running_under_its_record() {
    let r = local_rig();
    let id = r.entry();
    assert!(r.stored().unwrap().entry_created);
    r.tokens.set(&id, &Secret::new("pat-local".into())).unwrap();
    r.shell.repoint_instance(&id, NEW).await.unwrap();

    let entries = r.shell.instances();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].id, id);
    assert_eq!(entries[0].name, crate::shell::local::local_name());
    assert_eq!(entries[0].origin.as_str(), NEW);
    assert!(!entries[0].local, "no longer the local entry");
    assert!(r.local_entries().is_empty());
    // The server is untouched, and so is its record.
    assert_eq!(r.fake.stops(), 0);
    assert_eq!(
        r.fake.state(),
        State::Ready {
            url: URL.to_owned()
        }
    );
    let record = r.stored().expect("the record stays");
    assert!(
        record.entry_created,
        "so no new entry appears at the next ready"
    );
    assert!(record.home_exists());
    // The token is revoked at the local address and deleted.
    assert_eq!(
        r.api.revokes(),
        vec![(URL.to_owned(), "pat-local".to_owned())]
    );
    assert!(r.tokens.get(&id).unwrap().is_none());

    // The next `ready` creates no "This Mac" entry.
    r.fake.emit_ready(URL);
    assert_eq!(r.shell.instances().len(), 1);
    assert!(r.local_entries().is_empty());
}
