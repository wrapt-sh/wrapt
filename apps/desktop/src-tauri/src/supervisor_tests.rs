// Included into `watcher::tests` (it shares the fakes).

use crate::supervisor::Supervisor;

const ID2: &str = "0190a1b2-0000-4000-8000-000000000002";

type TestSupervisor = Supervisor<
    FakeConnector,
    FakeFactory,
    Arc<MemoryTokenStore>,
    FakeNotifier,
    FakeBadges,
    FixedClock,
    ZeroRandom,
>;

impl Default for ZeroRandom {
    fn default() -> Self {
        Self
    }
}

fn second(rig: &Rig) -> (Instance, FakeInbox) {
    let inbox = FakeInbox::default();
    rig.deps
        .inboxes
        .1
        .lock()
        .unwrap()
        .insert("https://home.example".to_owned(), inbox.clone());
    let instance = Instance {
        id: ID2.to_owned(),
        name: "Home".to_owned(),
        origin: Origin::parse("https://home.example").unwrap(),
        last_used: 0,
        local: false,
    };
    (instance, inbox)
}

fn share(rig: &Rig, id: &str) -> Option<u32> {
    rig.badges.0.lock().unwrap().get(id).copied()
}

#[tokio::test(start_paused = true)]
async fn one_watcher_per_instance_that_has_a_token() {
    let rig = rig();
    let (home, _) = second(&rig);
    let _a = rig.socket.add();
    let _b = rig.socket.add();
    let sup = TestSupervisor::new(Arc::clone(&rig.deps));
    sup.sync(&[rig.instance.clone(), home]);
    settle().await;
    assert_eq!(rig.socket.connects(), 1, "the signed-out instance has no watcher");
    assert_eq!(sup.active(), 1);
    // The same list again changes nothing.
    sup.sync(std::slice::from_ref(&rig.instance));
    settle().await;
    assert_eq!(rig.socket.connects(), 1);
    sup.stop_all().await;
}

#[tokio::test(start_paused = true)]
async fn a_sign_in_completing_starts_the_watcher() {
    let rig = rig();
    let (home, _) = second(&rig);
    let _a = rig.socket.add();
    let _b = rig.socket.add();
    let sup = TestSupervisor::new(Arc::clone(&rig.deps));
    let both = [rig.instance.clone(), home];
    sup.sync(&both);
    settle().await;
    assert_eq!(rig.socket.connects(), 1);
    rig.tokens.set(ID2, &Secret::new("pat-home".to_owned())).unwrap();
    sup.sync(&both);
    settle().await;
    assert_eq!(rig.socket.connects(), 2);
    assert_eq!(sup.active(), 2);
    sup.stop_all().await;
}

#[tokio::test(start_paused = true)]
async fn removing_an_instance_stops_its_watcher_and_clears_its_traces() {
    let rig = rig();
    rig.inbox.set(vec![item("old", 1), item("old2", 2)]);
    let tx = rig.socket.add();
    let sup = TestSupervisor::new(Arc::clone(&rig.deps));
    sup.sync(std::slice::from_ref(&rig.instance));
    settle().await;
    assert_eq!(share(&rig, ID), Some(2));
    assert!(!rig.deps.store.load(ID).fresh, "the notified file exists");
    rig.inbox.set(vec![item("new", 5), item("old", 1), item("old2", 2)]);
    tx.send(notice()).unwrap();
    settle().await;
    assert_eq!(rig.notifier.count(), 1);

    sup.sync(&[]);
    settle().await;
    assert_eq!(sup.active(), 0);
    assert_eq!(share(&rig, ID), None, "badge share cleared");
    assert!(rig.deps.store.load(ID).fresh, "notified file deleted");
    assert_eq!(*rig.notifier.1.lock().unwrap(), vec![ID.to_owned()], "pending clicks dropped");
    // Nothing runs any more, whatever arrives.
    let _ = tx.send(notice());
    tokio::time::sleep(Duration::from_secs(120)).await;
    assert_eq!(rig.notifier.count(), 1);
}

#[tokio::test(start_paused = true)]
async fn each_instance_keeps_its_own_share_and_removal_drops_only_its_own() {
    let rig = rig();
    let (home, home_inbox) = second(&rig);
    rig.tokens.set(ID2, &Secret::new("pat-home".to_owned())).unwrap();
    rig.inbox.set(vec![item("a", 1)]);
    home_inbox.set(vec![item("h1", 1), item("h2", 2), item("h3", 3)]);
    let _a = rig.socket.add();
    let _b = rig.socket.add();
    let sup = TestSupervisor::new(Arc::clone(&rig.deps));
    sup.sync(&[rig.instance.clone(), home.clone()]);
    settle().await;
    assert_eq!(share(&rig, ID), Some(1));
    assert_eq!(share(&rig, ID2), Some(3));
    sup.sync(&[home]);
    settle().await;
    assert_eq!(share(&rig, ID), None);
    assert_eq!(share(&rig, ID2), Some(3));
    sup.stop_all().await;
}

#[tokio::test(start_paused = true)]
async fn a_replaced_token_restarts_the_watcher_with_the_new_bearer() {
    let rig = rig();
    let _a = rig.socket.add();
    let _b = rig.socket.add();
    let sup = TestSupervisor::new(Arc::clone(&rig.deps));
    let list = [rig.instance.clone()];
    sup.sync(&list);
    settle().await;
    rig.tokens.set(ID, &Secret::new("pat-2".to_owned())).unwrap();
    sup.sync(&list);
    settle().await;
    assert_eq!(
        *rig.socket.0.bearers.lock().unwrap(),
        vec!["Bearer pat-1".to_owned(), "Bearer pat-2".to_owned()]
    );
    assert_eq!(sup.active(), 1);
    sup.stop_all().await;
}

#[tokio::test(start_paused = true)]
async fn a_token_that_went_away_stops_the_watcher_but_keeps_the_notified_file() {
    let rig = rig();
    rig.inbox.set(vec![item("a", 1)]);
    let _a = rig.socket.add();
    let sup = TestSupervisor::new(Arc::clone(&rig.deps));
    let list = [rig.instance.clone()];
    sup.sync(&list);
    settle().await;
    rig.tokens.delete(ID).unwrap();
    sup.sync(&list);
    settle().await;
    assert_eq!(sup.active(), 0);
    assert_eq!(share(&rig, ID), None);
    assert!(!rig.deps.store.load(ID).fresh);
}

#[tokio::test(start_paused = true)]
async fn a_watcher_that_ended_on_4401_is_not_restarted_until_the_token_changes() {
    let rig = rig();
    let tx = rig.socket.add();
    let _b = rig.socket.add();
    let sup = TestSupervisor::new(Arc::clone(&rig.deps));
    let list = [rig.instance.clone()];
    sup.sync(&list);
    settle().await;
    tx.send(Event::Closed(Some(4401))).unwrap();
    settle().await;
    sup.sync(&list);
    settle().await;
    assert_eq!(rig.socket.connects(), 1);
    assert_eq!(sup.active(), 0);
    rig.tokens.set(ID, &Secret::new("pat-new".to_owned())).unwrap();
    sup.sync(&list);
    settle().await;
    assert_eq!(rig.socket.connects(), 2);
    sup.stop_all().await;
}
