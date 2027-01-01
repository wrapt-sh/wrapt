#![allow(clippy::unwrap_used)]
//! A contract between two programs: the client and the server's half that `contract` writes.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use wrapt_core::remote::{Call, Carried, Carrier, Lost, Unserved};
use wrapt_core::{Clock, Ctx, ErrorCode, Timestamp};

/// Everything here answers at once.
fn done<T>(future: impl Future<Output = T>) -> T {
    match pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("waits for something"),
    }
}

#[derive(Debug)]
struct Noon;

impl Clock for Noon {
    fn now(&self) -> Timestamp {
        "2027-01-01T12:00:00Z".parse().unwrap()
    }
}

fn maya() -> Ctx {
    Ctx::system("a test", Arc::new(Noon))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ShelfError {
    Full { places: u32 },
    Lost(String),
}

impl From<Lost> for ShelfError {
    fn from(lost: Lost) -> Self {
        Self::Lost(format!("{}: {lost}", lost.code().as_str()))
    }
}

/// What is written on a book, borrowed.
#[derive(Debug, Serialize)]
pub struct Label<'a> {
    title: &'a str,
}

/// The same, owned.
#[derive(Debug, Serialize, Deserialize)]
pub struct SentLabel {
    title: String,
}

impl<'a> From<&'a SentLabel> for Label<'a> {
    fn from(sent: &'a SentLabel) -> Self {
        Self { title: &sent.title }
    }
}

#[wrapt_core::contract(remote = "shelf")]
#[async_trait]
pub trait Shelf: Send + Sync {
    #[allow(clippy::too_many_arguments)] // one of each kind
    async fn put(
        &self,
        cx: &Ctx,
        title: &str,
        authors: &[&str],
        pages: &[u32],
        note: Option<&str>,
        about: Cow<'_, str>,
        copies: Option<u32>,
        #[sent_as(SentLabel)] label: &Label<'_>,
    ) -> Result<BTreeMap<String, u32>, ShelfError>;

    async fn clear(&self) -> Result<(), ShelfError>;

    async fn places(&self, _floor: u32) -> Result<u32, ShelfError> {
        Ok(0)
    }

    #[in_process = "a lock"]
    async fn hold(&self) -> Result<u32, ShelfError> {
        Ok(1)
    }
}

struct Oak;

#[async_trait]
impl Shelf for Oak {
    async fn put(
        &self,
        cx: &Ctx,
        title: &str,
        authors: &[&str],
        pages: &[u32],
        note: Option<&str>,
        about: Cow<'_, str>,
        copies: Option<u32>,
        label: &Label<'_>,
    ) -> Result<BTreeMap<String, u32>, ShelfError> {
        if title == "Too many" {
            return Err(ShelfError::Full { places: 3 });
        }
        let line = format!(
            "{title} by {} ({note:?}, {about}, {copies:?}, {}) at {}",
            authors.join(" and "),
            label.title,
            cx.now()
        );
        Ok(BTreeMap::from([(line, pages.iter().sum())]))
    }

    async fn clear(&self) -> Result<(), ShelfError> {
        Ok(())
    }

    async fn places(&self, floor: u32) -> Result<u32, ShelfError> {
        Ok(floor * 10)
    }

    async fn hold(&self) -> Result<u32, ShelfError> {
        Ok(2)
    }
}

/// The other program, in the same one: what it was asked, and what it says when it does not serve.
struct Beside {
    asked: Mutex<Vec<String>>,
    instead: Option<Result<Vec<u8>, Lost>>,
}

impl Beside {
    fn new(instead: Option<Result<Vec<u8>, Lost>>) -> Arc<Self> {
        Arc::new(Self {
            asked: Mutex::default(),
            instead,
        })
    }
}

impl Carrier for Beside {
    fn carry<'a>(&'a self, call: Call<'a>) -> Carried<'a> {
        Box::pin(async move {
            self.asked.lock().unwrap().push(format!(
                "{}/{} {} {}",
                call.contract,
                call.method,
                call.cx.is_some(),
                String::from_utf8_lossy(call.arguments)
            ));
            if let Some(instead) = &self.instead {
                return instead.clone();
            }
            Ok(serve_shelf(&Oak, &maya(), call.method, call.arguments)
                .await
                .unwrap())
        })
    }
}

fn put(shelf: &dyn Shelf, title: &str) -> Result<BTreeMap<String, u32>, ShelfError> {
    done(shelf.put(
        &maya(),
        title,
        &["Ada", "Tom"],
        &[3, 4],
        Some("old"),
        Cow::Borrowed("trees"),
        None,
        &Label { title: "A1" },
    ))
}

#[test]
fn a_call_reaches_the_service_in_the_other_program() {
    let beside = Beside::new(None);
    let shelf = RemoteShelf::new(beside.clone());
    let answer = put(&shelf, "Oaks").unwrap();
    let line = "Oaks by Ada and Tom (Some(\"old\"), trees, None, A1) at 2027-01-01T12:00:00Z";
    assert_eq!(answer, BTreeMap::from([(line.to_owned(), 7)]));
    assert_eq!(done(shelf.clear()), Ok(()));
    // Its own answer, not the default body of the trait.
    assert_eq!(done(shelf.places(4)), Ok(40));
    // This one stays here: the default body.
    assert_eq!(done(shelf.hold()), Ok(1));
    assert_eq!(
        *beside.asked.lock().unwrap(),
        [
            r#"shelf/put true {"about":"trees","authors":["Ada","Tom"],"copies":null,"label":{"title":"A1"},"note":"old","pages":[3,4],"title":"Oaks"}"#,
            "shelf/clear false {}",
            r#"shelf/places false {"floor":4}"#,
        ]
    );
    assert_eq!(RemoteShelf::METHODS, ["put", "clear", "places"]);
}

#[test]
fn an_error_of_the_service_arrives_whole() {
    let shelf = RemoteShelf::new(Beside::new(None));
    assert_eq!(put(&shelf, "Too many"), Err(ShelfError::Full { places: 3 }));
}

#[test]
fn what_fails_on_the_way_is_the_error_of_the_contract() {
    let refused = Lost::Refused {
        code: ErrorCode::Forbidden,
        message: "not accepted".into(),
    };
    assert_eq!(format!("{refused:?}"), "Refused { code: Forbidden, .. }");
    for (instead, text) in [
        // What the other program said is for the one who asked, not for a log.
        (Err(refused), "forbidden: refused: forbidden"),
        (
            Err(Lost::NotReached("it is off".into())),
            "service_unavailable: not reached: it is off",
        ),
        // Something else than an answer, an answer of another type, an error of a newer version.
        (Ok(b"<html>".to_vec()), "service_unavailable: no answer: "),
        (
            Ok(br#"{"ok":7}"#.to_vec()),
            "service_unavailable: no answer: ",
        ),
        (
            Ok(br#"{"error":"Burnt"}"#.to_vec()),
            "service_unavailable: no answer: ",
        ),
    ] {
        let shelf = RemoteShelf::new(Beside::new(Some(instead)));
        let Err(ShelfError::Lost(said)) = put(&shelf, "Oaks") else {
            panic!("{text}");
        };
        assert!(said.starts_with(text), "{said}");
    }
}

#[test]
fn arguments_that_do_not_fit_reach_no_service() {
    let serve = |method: &str, arguments: &str| {
        done(serve_shelf(&Oak, &maya(), method, arguments.as_bytes()))
            .map(|answer| String::from_utf8(answer).unwrap())
    };
    assert_eq!(serve("clear", ""), Ok(r#"{"ok":null}"#.to_owned()));
    // A field that this version does not know.
    assert_eq!(
        serve("places", r#"{"floor":2,"wing":"a"}"#),
        Ok(r#"{"ok":20}"#.to_owned())
    );
    assert_eq!(serve("hold", "{}"), Err(Unserved::NoSuchMethod));
    assert_eq!(serve("burn", "{}"), Err(Unserved::NoSuchMethod));
    for (method, arguments, names) in [
        ("places", r#"{"floor":"two"}"#, "`floor`"),
        ("places", "{}", "`floor`"),
        ("places", "[1]", "not an object"),
        ("put", r#"{"title":"Oaks"}"#, "`authors`"),
    ] {
        let Err(Unserved::Unreadable(text)) = serve(method, arguments) else {
            panic!("{method} {arguments}");
        };
        assert!(text.contains(names), "{text}");
    }
}

/// A method without a body that another program cannot answer. The name is one that the manifest of
/// a plugin `acme-desk` allows.
#[wrapt_core::contract(remote = "acme_desk_doors")]
#[async_trait]
pub trait Door: Send + Sync {
    /// Opens it.
    async fn open(&self, by: &str) -> Result<bool, ShelfError>;

    #[in_process = "a sound"]
    fn knock(&self);
}

#[test]
fn a_client_that_cannot_be_the_whole_trait_has_the_other_methods() {
    struct Bell(RemoteDoor);

    #[async_trait]
    impl Door for Bell {
        async fn open(&self, by: &str) -> Result<bool, ShelfError> {
            self.0.open(by).await
        }

        fn knock(&self) {}
    }

    let bell = Bell(RemoteDoor::new(Beside::new(Some(Ok(
        br#"{"ok":true}"#.to_vec()
    )))));
    bell.knock();
    assert_eq!(done(bell.open("Maya")), Ok(true));
    assert_eq!(RemoteDoor::CONTRACT, "acme_desk_doors");
}
