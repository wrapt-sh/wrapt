//! The note of a counter, which several people write at the same time, through the real server and
//! the real program.

use std::time::Duration;

use reqwest::Method;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Error;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use uuid::Uuid;
use wrapt_collab::contract::socket::{Msg, Peer, Ws};
use wrapt_identity::FIXTURE_PEOPLE;

use crate::between::{Between, Fate};
use crate::remove::{REQUESTS, privacy};
use crate::target::{Target, start, switch};
use crate::world::{ID, ORIGIN, Version, Who, World};

const SOON: Duration = Duration::from_secs(20);

/// A browser's handshake: the socket, or the status of the refusal.
async fn handshake(world: &World, path: &str, cookie: &str, origin: &str) -> Result<Ws, u16> {
    let address = world.server().base.replacen("http://", "ws://", 1);
    let mut request = format!("{address}{path}").into_client_request().unwrap();
    let headers = request.headers_mut();
    if !cookie.is_empty() {
        headers.insert("Cookie", cookie.parse().unwrap());
    }
    headers.insert("Origin", origin.parse().unwrap());
    // A browser takes a frame of any size.
    let any = WebSocketConfig::default()
        .max_frame_size(None)
        .max_message_size(None);
    match tokio_tungstenite::connect_async_with_config(request, Some(any), false).await {
        Ok((stream, _)) => Ok(Ws {
            stream,
            ended: None,
        }),
        Err(Error::Http(answer)) => Err(answer.status().as_u16()),
        Err(other) => panic!("{other}"),
    }
}

async fn open(world: &World, who: Who) -> Result<Ws, u16> {
    let cookie = world.server().cookie(who).to_owned();
    handshake(world, "/counters/live", &cookie, ORIGIN).await
}

/// A socket as soon as the plugin works: a browser tries again after a 503.
async fn connect(world: &World, who: Who) -> Ws {
    world
        .until("the plugin takes sockets", async || {
            match open(world, who).await {
                Ok(socket) => Some(socket),
                Err(status) => {
                    assert_eq!(status, 503);
                    None
                }
            }
        })
        .await
}

/// A page with the note open.
async fn page(world: &World, who: Who, note: Uuid) -> Peer {
    let mut page = Peer::new(connect(world, who).await, note);
    page.join().await;
    assert!(page.joined.is_some(), "{:?}", page.controls);
    page
}

/// The page connects again and sends what it does not know to be saved.
async fn back(world: &World, who: Who, page: &mut Peer) {
    page.ws = connect(world, who).await;
    page.end = None;
    page.join().await;
    assert!(page.joined.is_some(), "{:?}", page.controls);
    page.await_saved().await;
}

/// What a page shows that is opened now.
async fn shown(world: &World, note: Uuid) -> String {
    page(world, Who::Maya, note).await.text()
}

/// Takes what comes until nothing does for `quiet`, or the socket ends.
async fn listen(page: &mut Peer, quiet: Duration) {
    while page.end.is_none() && page.step(quiet).await {}
}

async fn same(one: &mut Peer, other: &mut Peer) {
    for _ in 0..100 {
        listen(one, Duration::from_millis(20)).await;
        listen(other, Duration::from_millis(20)).await;
        if one.text() == other.text() {
            return;
        }
    }
    panic!("{:?} and {:?}", one.text(), other.text());
}

async fn a_note(world: &World) -> (String, Uuid) {
    let key = world.create("Cups of tea").await;
    let id = id_of(world, &key).await;
    (key, id)
}

async fn id_of(world: &World, key: &str) -> Uuid {
    let id = format!("SELECT id FROM counters.counter WHERE key = '{key}'");
    world.one(&id).await
}

/// Writes words until the socket ends, and answers those that the page was told are saved.
async fn write_until_it_ends(page: &mut Peer, name: &str) -> Vec<String> {
    let already = page.sent;
    let mut words = Vec::new();
    while page.end.is_none() {
        let word = format!("{name}{} ", words.len());
        page.insert(0, &word).await;
        words.push(word);
        listen(page, Duration::from_millis(5)).await;
        assert!(words.len() < 5000, "the socket does not end");
    }
    words.truncate(usize::try_from(page.persisted.saturating_sub(already)).unwrap());
    words
}

#[tokio::test(flavor = "multi_thread")]
async fn two_people_write_one_note_and_a_crash_loses_nothing() {
    let world = World::with_plugin().await;
    let (_, note) = a_note(&world).await;
    let mut maya = page(&world, Who::Maya, note).await;
    let mut tom = page(&world, Who::Tom, note).await;
    tokio::join!(maya.insert(0, "milk "), tom.insert(0, "sugar "));
    tokio::join!(maya.await_saved(), tom.await_saved());
    same(&mut maya, &mut tom).await;
    assert!(maya.text().contains("milk ") && maya.text().contains("sugar "));

    // The program ends in the middle of their writing.
    let (by_maya, by_tom, ()) = tokio::join!(
        write_until_it_ends(&mut maya, "m"),
        write_until_it_ends(&mut tom, "t"),
        async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            world.kill();
        }
    );
    assert!(!by_maya.is_empty() && !by_tom.is_empty());
    // What the pages were told is saved is there, without the pages.
    let after = shown(&world, note).await;
    for word in by_maya.iter().chain(&by_tom) {
        assert!(after.contains(word.as_str()), "{word} is lost");
    }
    // They write on, and then are back with everything.
    maya.insert(0, "honey ").await;
    tokio::join!(
        back(&world, Who::Maya, &mut maya),
        back(&world, Who::Tom, &mut tom)
    );
    same(&mut maya, &mut tom).await;
    assert!(maya.text().contains("honey "));
    assert_eq!(shown(&world, note).await, maya.text());
}

/// The plugin is paused for a copy of the instance, goes on, and is then updated, while two people
/// write all the time.
#[tokio::test(flavor = "multi_thread")]
async fn a_pause_and_an_update_keep_every_word_that_a_page_saw_as_saved() {
    let mut world = World::with_plugin().await;
    let (_, note) = a_note(&world).await;
    let mut maya = page(&world, Who::Maya, note).await;
    let mut tom = page(&world, Who::Tom, note).await;

    let id = an_attempt(&world).await;
    let freezer = world.app().freezer();
    let (by_maya, by_tom, ()) = tokio::join!(
        write_until_it_ends(&mut maya, "m"),
        write_until_it_ends(&mut tom, "t"),
        async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            freezer.freeze(id).await.unwrap();
        }
    );
    // The browser hears that it should come back.
    assert_eq!((maya.end, tom.end), (Some(Some(1012)), Some(Some(1012))));
    assert!(!by_maya.is_empty() && !by_tom.is_empty());
    assert_eq!(world.plugin().await["program"]["state"], "paused");
    assert_eq!(open(&world, Who::Maya).await.err(), Some(503));
    // The copy begins here: nothing is saved any more.
    let changes = "SELECT count(*) FROM counters.doc_update";
    let saved: i64 = world.one(changes).await;
    maya.insert(0, "honey ").await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(world.one::<i64>(changes).await, saved);

    freezer.unfreeze(id).await.unwrap();
    let after = shown(&world, note).await;
    for word in by_maya.iter().chain(&by_tom) {
        assert!(after.contains(word.as_str()), "{word} is lost");
    }
    assert!(!after.contains("honey"));
    tokio::join!(
        back(&world, Who::Maya, &mut maya),
        back(&world, Who::Tom, &mut tom)
    );

    // The same with a new version, whose tables change.
    let between = Between::new();
    let script = between.script();
    world
        .publish(&[Version {
            number: "1.1.0",
            migration: Some("ALTER TABLE counters.doc_update ADD COLUMN reason text;"),
            script: Some(&script),
            ..Version::default()
        }])
        .await;
    let (by_maya, by_tom, ()) = tokio::join!(
        write_until_it_ends(&mut maya, "n"),
        write_until_it_ends(&mut tom, "u"),
        async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let (status, answer) = world.update("1.1.0").await;
            assert_eq!(status, 200, "{answer}\n{}", world.log());
        }
    );
    assert!(!by_maya.is_empty() && !by_tom.is_empty());
    world.running().await;
    let after = shown(&world, note).await;
    for word in by_maya.iter().chain(&by_tom) {
        assert!(after.contains(word.as_str()), "{word} is lost");
    }
    tokio::join!(
        back(&world, Who::Maya, &mut maya),
        back(&world, Who::Tom, &mut tom)
    );
    same(&mut maya, &mut tom).await;
    assert!(maya.text().contains("honey "));
    assert_eq!(between.seen(Fate::Lost), 0);
}

/// A move that begins as soon as somebody freezes the instance for it.
async fn an_attempt(world: &World) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO relocation.attempt (id, state, created_at, updated_at) \
         VALUES ($1, 'draft', now(), now())",
    )
    .bind(id)
    .execute(world.test.admin())
    .await
    .unwrap();
    id
}

/// The database refuses what a page writes. Then the plugin does not become quiet: nobody gets a
/// copy of its data, and the page still has its words and saves them later.
#[tokio::test(flavor = "multi_thread")]
async fn while_a_word_cannot_be_saved_nothing_is_copied() {
    let mut world = World::with_plugin().await;
    let (_, note) = a_note(&world).await;
    let mut maya = page(&world, Who::Maya, note).await;
    maya.insert(0, "first ").await;
    maya.await_saved().await;
    let admin = world.test.admin().clone();
    let run = async |sql: &'static str| sqlx::raw_sql(sql).execute(&admin).await.unwrap();
    run(
        "CREATE FUNCTION public.refuse() RETURNS trigger LANGUAGE plpgsql \
         AS $$ BEGIN RAISE EXCEPTION 'no space'; END $$; \
         CREATE TRIGGER refuse BEFORE INSERT ON counters.doc_update \
         FOR EACH ROW EXECUTE FUNCTION public.refuse();",
    )
    .await;
    world
        .publish(&[Version {
            number: "1.1.0",
            ..Version::default()
        }])
        .await;

    // An update, which saves the data before.
    maya.insert(0, "second ").await;
    let (status, answer) = world.update("1.1.0").await;
    assert!((400..600).contains(&status), "{answer}");
    let why = "the program is still writing";
    assert!(
        world.log().contains(why) || answer.to_string().contains(why),
        "{answer}"
    );
    listen(&mut maya, Duration::from_secs(1)).await;
    assert_eq!(maya.end, Some(Some(1012)));
    world.running().await;
    assert_eq!(world.plugin().await["program"]["version"], "1.0.0");

    // A move. It waits for the plugin until it gives up or somebody cancels it.
    maya.ws = connect(&world, Who::Maya).await;
    maya.end = None;
    maya.join().await;
    listen(&mut maya, Duration::from_secs(1)).await;
    let id = an_attempt(&world).await;
    let freezer = world.app().freezer();
    let quiet = tokio::time::timeout(Duration::from_secs(12), freezer.freeze(id)).await;
    assert!(quiet.is_err(), "{quiet:?}");
    freezer.unfreeze(id).await.unwrap();

    run("DROP FUNCTION public.refuse() CASCADE").await;
    back(&world, Who::Maya, &mut maya).await;
    assert_eq!(shown(&world, note).await, "second first ");
    let (status, answer) = world.update("1.1.0").await;
    assert_eq!(status, 200, "{answer}\n{}", world.log());
}

/// Two people write while the instance moves to another server, and go on there.
#[tokio::test(flavor = "multi_thread")]
async fn a_move_takes_along_every_word_that_a_page_saw_as_saved() {
    let target = Target::new().await;
    let mut world = World::with_hooks(Some(target.hooks())).await;
    world.publish(&[Version::default()]).await;
    let (status, plugin) = world.install("1.0.0").await;
    assert_eq!(status, 200, "{plugin}");
    let (_, note) = a_note(&world).await;
    let mut maya = page(&world, Who::Maya, note).await;
    let mut tom = page(&world, Who::Tom, note).await;
    target.connect(&world).await;
    let (by_maya, by_tom, _) = tokio::join!(
        write_until_it_ends(&mut maya, "m"),
        write_until_it_ends(&mut tom, "t"),
        async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            start(&world, "ready").await
        }
    );
    assert!(!by_maya.is_empty() && !by_tom.is_empty());
    maya.insert(0, "honey ").await;

    switch(&world, &target, false).await.cancel();
    world.hooks = None;
    world.arrive(target).await;
    world.running().await;
    let after = shown(&world, note).await;
    for word in by_maya.iter().chain(&by_tom) {
        assert!(after.contains(word.as_str()), "{word} is lost");
    }
    assert!(!after.contains("honey"));
    tokio::join!(
        back(&world, Who::Maya, &mut maya),
        back(&world, Who::Tom, &mut tom)
    );
    same(&mut maya, &mut tom).await;
    assert!(maya.text().contains("honey "));
}

/// An update that is taken back: the new version never let a page in.
#[tokio::test(flavor = "multi_thread")]
async fn an_update_that_fails_loses_no_word() {
    let mut world = World::with_plugin().await;
    let (_, note) = a_note(&world).await;
    let mut maya = page(&world, Who::Maya, note).await;
    world
        .publish(&[Version {
            number: "1.1.0",
            migration: Some("ALTER TABLE counters.counter ADD COLUMN color text;"),
            script: Some("echo 'a broken release' >&2; exit 1"),
            ..Version::default()
        }])
        .await;
    let (words, ()) = tokio::join!(write_until_it_ends(&mut maya, "m"), async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let (status, answer) = world.update("1.1.0").await;
        assert!((400..600).contains(&status), "{answer}");
    });
    assert!(!words.is_empty());
    world.running().await;
    assert_eq!(world.plugin().await["program"]["version"], "1.0.0");
    let after = shown(&world, note).await;
    for word in &words {
        assert!(after.contains(word.as_str()), "{word} is lost");
    }
    back(&world, Who::Maya, &mut maya).await;
}

/// A counter in the project Halcyon, of which Tom is a member: the path of its members, his id and
/// the note.
async fn a_note_in_a_project(world: &World) -> (&'static str, Uuid, Uuid) {
    let platform = &world.app().platform;
    let isolation = wrapt_settings::GuardedWrite::for_key("projects.isolation").unwrap();
    let cx = world.maya();
    let set = platform.settings.write_guarded(&cx, isolation, json!(true));
    set.await.unwrap();
    platform.identity.evict_cached_all();
    let project = json!({"name": "Halcyon", "slug": "halcyon"});
    let project = world.post("/projects", project).await;
    let tom = FIXTURE_PEOPLE[1].id.as_uuid();
    let members = "/projects/halcyon/members";
    world.post(members, json!({"user_id": tom})).await;
    let counter = json!({"name": "Cups of tea", "project_id": project["id"]});
    let counter = world.post("/counters", counter).await;
    let note = id_of(world, counter["key"].as_str().unwrap()).await;
    (members, tom, note)
}

#[tokio::test(flavor = "multi_thread")]
async fn whoever_loses_access_loses_the_open_note() {
    let world = World::with_plugin().await;
    let (members, tom, note) = a_note_in_a_project(&world).await;
    let of_note = format!("SELECT key FROM counters.counter WHERE id = '{note}'");
    let key: String = world.one(&of_note).await;
    let project = format!("SELECT project_id FROM counters.counter WHERE id = '{note}'");
    let project: Uuid = world.one(&project).await;
    let other = json!({"name": "Cups of coffee", "project_id": project});
    let other = world.post("/counters", other).await;
    let other = id_of(&world, other["key"].as_str().unwrap()).await;

    let mut maya = page(&world, Who::Maya, note).await;
    let mut by_tom = page(&world, Who::Tom, note).await;
    by_tom.insert(0, "sugar ").await;
    by_tom.await_saved().await;

    // He leaves the project, and at once opens another note of it on the same socket.
    let member = format!("{members}/{tom}");
    let (status, gone) = world.call(Method::DELETE, &member, Value::Null).await;
    assert_eq!(status, 204, "{gone}");
    by_tom.ws.control(other, json!({"t": "join"})).await;
    let answer = loop {
        match by_tom.ws.next(SOON).await {
            Some(Msg::Control(note, answer)) if note == other => break answer,
            // The open note may be taken away first.
            Some(Msg::Control(_, closed)) if closed["t"] == "closed" => {
                by_tom.closed = Some(closed["reason"].as_str().unwrap().to_owned());
            }
            Some(Msg::End(code)) => panic!("the socket ended: {code:?}"),
            Some(_) => {}
            None => panic!("no answer"),
        }
    };
    assert_eq!(answer["t"], "closed", "{answer}");
    by_tom.until(SOON, |p| p.closed.is_some()).await;
    assert_eq!(by_tom.closed.as_deref(), Some("removed"));
    maya.insert(0, "a secret ").await;
    maya.await_saved().await;
    listen(&mut by_tom, Duration::from_millis(500)).await;
    assert_eq!(by_tom.text(), "sugar ");
    by_tom.join().await;
    assert_eq!(by_tom.closed.as_deref(), Some("not_found"));
    assert!(maya.end.is_none());

    // He comes back to the project.
    world.post(members, json!({"user_id": tom})).await;
    world
        .until("Tom sees the counter", async || {
            let (_, seen) = world
                .call_as(Who::Tom, Method::GET, "/counters", Value::Null)
                .await;
            seen.to_string().contains(&key).then_some(())
        })
        .await;
    let mut by_tom = page(&world, Who::Tom, note).await;

    // The plugin is switched off in this project, for everybody, and on again.
    let module = format!("/projects/halcyon/modules/{ID}");
    world.post(&format!("{module}:disable"), json!({})).await;
    for page in [&mut maya, &mut by_tom] {
        page.until(SOON, |p| p.closed.is_some()).await;
        assert_eq!(page.closed.as_deref(), Some("removed"));
    }
    world.post(&format!("{module}:enable"), json!({})).await;
    world
        .until("the note opens again", async || {
            let mut page = Peer::new(open(&world, Who::Maya).await.ok()?, note);
            page.join().await;
            page.joined.is_some().then_some(())
        })
        .await;
    let mut maya = page(&world, Who::Maya, note).await;
    let mut by_tom = page(&world, Who::Tom, note).await;

    // He signs out.
    let cookie = world.server().cookie(Who::Tom).to_owned();
    sign_out(&world, Who::Tom).await;
    by_tom.until(SOON, |p| p.end.is_some()).await;
    let again = handshake(&world, "/counters/live", &cookie, ORIGIN).await;
    assert_eq!(again.err(), Some(401));
    maya.insert(0, "still here ").await;
    maya.await_saved().await;
}

/// The project says so at once; nobody waits until the page asks again by itself, every ten seconds.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_hears_soon_that_its_project_is_closed_to_it() {
    let world = World::with_plugin().await;
    let (members, tom, note) = a_note_in_a_project(&world).await;
    let soon = Duration::from_secs(4);
    let mut by_tom = page(&world, Who::Tom, note).await;
    let member = format!("{members}/{tom}");
    let (status, gone) = world.call(Method::DELETE, &member, Value::Null).await;
    assert_eq!(status, 204, "{gone}");
    by_tom.until(soon, |p| p.closed.is_some()).await;
    assert_eq!(by_tom.closed.as_deref(), Some("removed"));

    let mut maya = page(&world, Who::Maya, note).await;
    let off = format!("/projects/halcyon/modules/{ID}:disable");
    world.post(&off, json!({})).await;
    maya.until(soon, |p| p.closed.is_some()).await;
    assert_eq!(maya.closed.as_deref(), Some("removed"));
}

/// What the page of the account does.
async fn sign_out(world: &World, who: Who) {
    let sessions = world.call_as(who, Method::GET, "/me/sessions", Value::Null);
    let (status, sessions) = sessions.await;
    assert_eq!(status, 200, "{sessions}");
    let own = sessions["items"].as_array().unwrap();
    let own = own.iter().find(|s| s["current"] == true).unwrap();
    let own = format!("/me/sessions/{}", own["id"].as_str().unwrap());
    let (status, answer) = world.call_as(who, Method::DELETE, &own, Value::Null).await;
    assert!((200..300).contains(&status), "{status} {answer}");
}

#[tokio::test(flavor = "multi_thread")]
async fn only_people_on_a_page_of_wrapt_get_a_socket() {
    let world = World::with_plugin().await;
    let (_, note) = a_note(&world).await;
    let maya = world.server().cookie(Who::Maya).to_owned();
    let live = "/counters/live";
    for (path, cookie, origin, status) in [
        (live, maya.as_str(), "https://evil.example", 403),
        (live, "", ORIGIN, 401),
        // Not one of the paths in the manifest.
        ("/counters/other", &maya, ORIGIN, 404),
    ] {
        let refused = handshake(&world, path, cookie, origin).await;
        assert_eq!(refused.err(), Some(status), "{path} from {origin}");
    }

    // A note larger than any request may be.
    let mut page_of_maya = Peer::new(connect(&world, Who::Maya).await, note);
    page_of_maya
        .insert(0, &"tea ".repeat(3 * 1024 * 1024))
        .await;
    listen(&mut page_of_maya, Duration::from_millis(200)).await;
    page_of_maya.join().await;
    page_of_maya.await_saved().await;
    assert_eq!(shown(&world, note).await.len(), 12 * 1024 * 1024);

    // One person does not take every place.
    let mut open_ones = Vec::new();
    let refused = loop {
        match open(&world, Who::Tom).await {
            Ok(socket) => open_ones.push(socket),
            Err(status) => break status,
        }
        assert!(open_ones.len() < 100);
    };
    assert_eq!((open_ones.len(), refused), (32, 429));
    assert!(open(&world, Who::Maya).await.is_ok());
    drop(open_ones);
    connect_after(&world, Who::Tom).await;
}

/// What a page does not fetch is not kept for it, and the others write on.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_that_stops_reading_holds_up_nobody() {
    let world = World::with_plugin().await;
    let (_, note) = a_note(&world).await;
    let mut maya = page(&world, Who::Maya, note).await;
    let mut asleep = page(&world, Who::Tom, note).await;
    // More than may wait for one page, and less than a page can fetch at once.
    for _ in 0..36 {
        maya.insert(0, &"tea ".repeat(128 * 1024)).await;
        maya.await_saved().await;
    }
    asleep.until(SOON, |p| p.end.is_some()).await;
    assert_eq!(asleep.end, Some(Some(4008)));
    back(&world, Who::Tom, &mut asleep).await;
    let all = maya.text().len();
    asleep.until(SOON, |p| p.text().len() == all).await;
}

/// A place is free again once a socket has ended.
async fn connect_after(world: &World, who: Who) {
    world
        .until("there is a place", async || open(world, who).await.ok())
        .await;
}

/// A plugin that is off or removed has no sockets. It still hands out the notes that a person wrote
/// in, and takes the person's name out of them with its own document engine.
#[tokio::test(flavor = "multi_thread")]
async fn a_removed_plugin_still_answers_for_people_in_its_notes() {
    let world = World::with_plugin().await;
    let (_, note) = a_note(&world).await;
    let tom = &FIXTURE_PEOPLE[1];
    let mut by_tom = page(&world, Who::Tom, note).await;
    by_tom
        .insert(0, &format!("Ask {} about the tea", tom.email))
        .await;
    by_tom.await_saved().await;
    // His name is in the stored changes.
    let named = format!(
        "SELECT EXISTS (SELECT 1 FROM counters.doc_update \
         WHERE position('{}'::bytea IN update) > 0)",
        tom.email
    );
    assert!(world.is(&named).await);

    let switch = async |how: &str| {
        let path = format!("/plugins/{ID}:{how}");
        world.post(&path, json!({})).await;
    };
    switch("disable").await;
    by_tom.until(SOON, |p| p.end.is_some()).await;
    assert_eq!(open(&world, Who::Maya).await.err(), Some(404));
    switch("enable").await;
    back(&world, Who::Tom, &mut by_tom).await;
    switch("remove").await;
    by_tom.until(SOON, |p| p.end.is_some()).await;
    assert_eq!(open(&world, Who::Maya).await.err(), Some(404));

    let id = privacy(&world, json!({"request_type": "access"})).await;
    let export = world.get(&format!("{REQUESTS}/{id}/export")).await;
    assert!(export.to_string().contains("about the tea"), "{export}");
    let erasure = json!({"request_type": "erasure", "erase_mode": "pseudonymize"});
    privacy(&world, erasure).await;
    assert!(!world.is(&named).await);
    let hints = "SELECT EXISTS (SELECT 1 FROM counters.doc_client WHERE actor_id = '";
    assert!(!world.is(&format!("{hints}{}')", tom.id)).await);

    switch("enable").await;
    let text = shown(&world, note).await;
    assert!(
        text.starts_with("Ask ") && text.ends_with(" about the tea"),
        "{text}"
    );
    assert!(!text.contains(&tom.email), "{text}");
}
