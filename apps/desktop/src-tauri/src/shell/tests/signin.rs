//! Sign-in on the local instance (OV3, T8): a `/auth/login` navigation of the local entry is
//! decided by a fresh `/auth/options` read; the window or the system browser.

use super::local::{LocalRig, URL, local_rig};
use super::*;
use crate::allowance::TTL_SECS;
use crate::api::AuthOptions;

fn login(path_and_query: &str) -> Url {
    Url::parse(&format!("http://127.0.0.1:7300{path_and_query}")).unwrap()
}

fn options(local: bool, local_sign_in: bool, setup_pending: bool) -> Result<AuthOptions, ApiError> {
    Ok(AuthOptions {
        local,
        local_sign_in,
        setup_pending,
    })
}

/// What the window's navigation handler does with a `/auth/login` navigation of the local
/// entry: the shell's decision, then the load it asks for.
async fn navigate(r: &LocalRig, id: &str, url: &Url) {
    let Navigation::Login {
        purpose,
        destination,
    } = r.shell.decide_navigation(id, url)
    else {
        panic!("not a login navigation: {url}");
    };
    r.shell
        .on_local_login_navigation(id, url, purpose, destination.as_deref())
        .await
        .unwrap();
}

fn authorize_opened(r: &LocalRig) -> bool {
    r.host
        .external()
        .iter()
        .any(|u| u.starts_with("http://127.0.0.1:7300/auth/desktop/authorize?"))
}

#[tokio::test]
async fn pending_setup_on_this_computer_loads_the_page_in_the_window_once() {
    let r = local_rig();
    let id = r.entry();
    r.api.set_options(options(true, false, true));
    let url = login("/auth/login");
    navigate(&r, &id, &url).await;
    assert_eq!(
        r.host.shown(),
        vec![(window_label(&id), url.as_str().to_owned())]
    );
    assert!(r.host.external().is_empty(), "no system browser");
    assert_eq!(r.api.options_calls(), vec![URL.to_owned()]);
    // The window's own navigation to that URL goes through once, and only once.
    assert!(r.shell.take_login_allowance(&id, &url));
    assert!(!r.shell.take_login_allowance(&id, &url));
}

#[tokio::test]
async fn local_mode_loads_the_page_in_the_window_also_for_a_step_up() {
    let r = local_rig();
    let id = r.entry();
    r.api.set_options(options(true, true, false));
    for path in [
        "/auth/login",
        "/auth/login?step_up=1&return=%2Fsettings%3Fa%3D1",
    ] {
        let url = login(path);
        navigate(&r, &id, &url).await;
        assert_eq!(
            r.host.shown().last().unwrap(),
            &(window_label(&id), url.as_str().to_owned())
        );
        assert!(r.shell.take_login_allowance(&id, &url), "{path}");
        assert!(!r.shell.take_login_allowance(&id, &url), "{path}");
    }
    assert!(r.host.external().is_empty());
    assert_eq!(r.api.options_calls().len(), 2);
}

#[tokio::test]
async fn an_account_exists_so_the_system_browser_signs_in() {
    let r = local_rig();
    let id = r.entry();
    r.api.set_options(options(true, false, false));
    navigate(&r, &id, &login("/auth/login")).await;
    assert!(authorize_opened(&r));
    assert!(r.host.shown().is_empty(), "nothing loads in the window");
    assert!(!r.shell.take_login_allowance(&id, &login("/auth/login")));
}

#[tokio::test]
async fn a_request_not_proven_local_never_loads_the_page_in_the_window() {
    let r = local_rig();
    let id = r.entry();
    r.api.set_options(options(false, true, true));
    navigate(&r, &id, &login("/auth/login")).await;
    assert!(authorize_opened(&r));
    assert!(r.host.shown().is_empty());
}

#[tokio::test]
async fn an_options_error_signs_in_through_the_system_browser() {
    for error in [
        ApiError::Network,
        ApiError::Status(503),
        ApiError::Malformed,
    ] {
        let r = local_rig();
        let id = r.entry();
        r.api.set_options(Err(error));
        navigate(&r, &id, &login("/auth/login?step_up=1&return=%2Fsettings")).await;
        assert!(authorize_opened(&r));
        assert!(r.host.shown().is_empty());
        let url = login("/auth/login?step_up=1&return=%2Fsettings");
        assert!(!r.shell.take_login_allowance(&id, &url));
    }
}

#[tokio::test]
async fn the_allowance_is_bound_to_the_window_and_the_url_and_expires() {
    let r = local_rig();
    let id = r.entry();
    r.api.set_options(options(true, true, false));
    let url = login("/auth/login");
    navigate(&r, &id, &url).await;
    // Another window, another URL: refused, and the allowance is still there.
    assert!(
        !r.shell
            .take_login_allowance("0190a1b2-0000-7000-8000-000000000009", &url)
    );
    assert!(
        !r.shell
            .take_login_allowance(&id, &login("/auth/login?step_up=1"))
    );
    assert!(!r.shell.take_login_allowance(&id, &login("/")));
    assert!(r.shell.take_login_allowance(&id, &url));

    navigate(&r, &id, &url).await;
    r.clock.fetch_add(TTL_SECS + 1, Ordering::SeqCst);
    assert!(!r.shell.take_login_allowance(&id, &url), "expired");

    navigate(&r, &id, &url).await;
    r.clock.fetch_add(TTL_SECS, Ordering::SeqCst);
    assert!(
        r.shell.take_login_allowance(&id, &url),
        "still valid at 10 s"
    );
}

#[tokio::test]
async fn the_decision_follows_the_mode_as_it_changes_on_the_same_entry() {
    let r = local_rig();
    let id = r.entry();
    let url = login("/auth/login");

    // 1. Before the owner exists: setup is pending.
    r.api.set_options(options(true, false, true));
    navigate(&r, &id, &url).await;
    assert_eq!(r.host.shown().len(), 1);
    assert!(r.shell.take_login_allowance(&id, &url));
    assert!(r.host.external().is_empty());

    // 2. Local mode (setup complete, signs in without a form).
    r.api.set_options(options(true, true, false));
    navigate(&r, &id, &url).await;
    assert_eq!(r.host.shown().len(), 2);
    assert!(r.shell.take_login_allowance(&id, &url));
    assert!(r.host.external().is_empty());

    // 3. An account exists: the system browser.
    r.api.set_options(options(true, false, false));
    navigate(&r, &id, &url).await;
    assert_eq!(r.host.shown().len(), 2, "no third window load");
    assert!(authorize_opened(&r));
    assert!(!r.shell.take_login_allowance(&id, &url));

    // Every decision read the options afresh.
    assert_eq!(r.api.options_calls().len(), 3);
}

#[tokio::test]
async fn an_entry_that_is_not_local_behaves_as_before_and_reads_no_options() {
    let r = rig();
    // The navigation rule is the same; the sign-in goes to the system browser at once.
    let url = Url::parse("https://work.example/auth/login").unwrap();
    assert!(!r.shell.is_local_instance(&r.id));
    let Navigation::Login {
        purpose,
        destination,
    } = r.shell.decide_navigation(&r.id, &url)
    else {
        panic!("login")
    };
    r.api.set_options(options(true, true, true));
    r.shell
        .on_local_login_navigation(&r.id, &url, purpose, destination.as_deref())
        .await
        .unwrap();
    assert!(r.api.options_calls().is_empty());
    assert!(r.host.shown().is_empty());
    assert!(
        r.host
            .external()
            .last()
            .unwrap()
            .starts_with("https://work.example/auth/desktop/authorize?")
    );
    // No allowance exists for it, whatever the URL.
    assert!(!r.shell.take_login_allowance(&r.id, &url));
}

#[tokio::test]
async fn a_navigation_outside_the_local_origin_is_not_a_sign_in_page() {
    let r = local_rig();
    let id = r.entry();
    r.api.set_options(options(true, true, true));
    let elsewhere = Url::parse("https://other.example/auth/login").unwrap();
    r.shell
        .on_local_login_navigation(&id, &elsewhere, Purpose::SignIn, None)
        .await
        .unwrap();
    assert!(r.host.shown().is_empty());
    assert!(!r.shell.take_login_allowance(&id, &elsewhere));
}

#[tokio::test]
async fn the_local_entry_opens_with_no_automatic_sign_in_and_the_allowance_is_not_a_navigation_rule()
 {
    let r = local_rig();
    let id = r.entry();
    r.shell.open_instance(&id, None).await.unwrap();
    assert!(r.host.external().is_empty());
    // With no allowance, a login URL of the local origin is still the intercepted navigation.
    assert!(matches!(
        r.shell.decide_navigation(&id, &login("/auth/login")),
        Navigation::Login { .. }
    ));
    assert_eq!(
        r.shell.decide_navigation(&id, &login("/t/T-1")),
        Navigation::Allow
    );
}

#[tokio::test]
async fn an_allowance_lets_exactly_that_navigation_through_the_decision() {
    let r = local_rig();
    let id = r.entry();
    r.api.set_options(options(true, false, true));
    let url = login("/auth/login");
    navigate(&r, &id, &url).await;
    assert_eq!(r.shell.decide_navigation(&id, &url), Navigation::Allow);
    // Used up: the next one is intercepted again.
    assert!(matches!(
        r.shell.decide_navigation(&id, &url),
        Navigation::Login { .. }
    ));
}

/// The options read is slow and the person switches to the list
/// meanwhile. The page loads in its own webview where it is; the list stays in front.
#[tokio::test]
async fn a_slow_local_sign_in_decision_does_not_take_the_window_back() {
    let r = local_rig();
    let id = r.entry();
    r.fake.script(super::local::Script::Ready(URL));
    r.shell.open_instance(&id, None).await.unwrap();
    assert_eq!(
        r.host.front(),
        Some(crate::screen::Front::Wrapt(id.clone()))
    );
    r.api.set_options(options(true, false, true));
    let gate = r.api.gate_options();
    let url = login("/auth/login");
    let ((), ()) = tokio::join!(navigate(&r, &id, &url), async {
        until(|| r.api.options_calls().len() == 1).await;
        r.shell.show_switcher();
        gate.store(true, Ordering::SeqCst);
    });
    assert_eq!(r.host.front(), Some(crate::screen::Front::Page));
    assert_eq!(
        r.host.shown().last().unwrap(),
        &(window_label(&id), url.as_str().to_owned()),
        "loaded in its own webview"
    );
}
