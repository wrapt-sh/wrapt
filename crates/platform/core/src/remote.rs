//! A contract that another program answers.
//!
//! `#[wrapt_core::contract(remote = "name")]` on a trait writes both halves of it:
//!
//! * `Remote<Trait>`, the client: it implements the trait, and hands every call to a [`Carrier`];
//! * `serve_<trait>`, the server's half: it reads the arguments of a call, calls the service and
//!   writes the answer.
//!
//! What lies between them (a socket, signatures, who may call what) is the carrier's business.
//! Both sides of the link between Wrapt and a plugin use the same two halves.
//!
//! ```
//! use wrapt_core::Ctx;
//! use wrapt_core::remote::Lost;
//!
//! #[derive(Debug, serde::Serialize, serde::Deserialize)]
//! pub enum CountError {
//!     Unknown,
//!     Unavailable,
//! }
//!
//! impl From<Lost> for CountError {
//!     fn from(_: Lost) -> Self {
//!         Self::Unavailable
//!     }
//! }
//!
//! #[wrapt_core::contract(remote = "counters")]
//! #[async_trait::async_trait]
//! pub trait Counters: Send + Sync {
//!     async fn value(&self, cx: &Ctx, name: &str) -> Result<u64, CountError>;
//! }
//!
//! assert_eq!(RemoteCounters::CONTRACT, "counters");
//! assert_eq!(RemoteCounters::METHODS, ["value"]);
//! ```
//!
//! **On the way** a call is a contract, a method and a JSON object with the arguments under the
//! names they have in the trait (`_name` in a default body is `name`). So the name of an argument
//! is part of the contract. An argument that the sender does not know is `null` for the receiver.
//! The caller (`&Ctx`) is not among them. The answer is `{"ok": …}` or `{"error": …}` with the
//! trait's own error, whole.
//!
//! **What fails on the way** is a [`Lost`]. The trait's error is made from it, so every method
//! returns a `Result` whose error is `From<Lost>`.
//!
//! **What stays in one program.** A method with `#[in_process = "why"]` is left out of both halves.
//! With a default body the client uses that. When a method without one is left out, the client
//! cannot implement the trait: it has the other methods under the same names, and whoever needs the
//! trait implements it around the client by hand.
//!
//! **Which methods may be called** is for the side that serves to say, by name. A new method of
//! a trait is in both halves at once, and must not be open to everybody because of that.

use std::future::Future;
use std::pin::Pin;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::ErrorCode;
use crate::{Ctx, wire};

/// A call on its way to another program.
#[derive(Debug, Clone, Copy)]
pub struct Call<'a> {
    /// The name of the contract.
    pub contract: &'static str,
    /// The method.
    pub method: &'static str,
    /// Who it is for. `None` when the method does not ask.
    pub cx: Option<&'a Ctx>,
    /// The arguments by name, as JSON.
    pub arguments: &'a [u8],
}

/// The answer to a [`Call`] as it came, or why there is none.
pub type Carried<'a> = Pin<Box<dyn Future<Output = Result<Vec<u8>, Lost>> + Send + 'a>>;

/// Brings a call to the program that answers it, and the answer back.
pub trait Carrier: Send + Sync {
    /// Asks and waits.
    fn carry<'a>(&'a self, call: Call<'a>) -> Carried<'a>;
}

/// Why a call has no answer. As a text, also for debugging, it has none of the other program's
/// words: they may name people, and the text goes into logs.
#[derive(Clone, PartialEq, Eq, thiserror::Error)]
pub enum Lost {
    /// The other program was not reached, or had no time: it has done nothing.
    #[error("not reached: {0}")]
    NotReached(String),
    /// The call was sent and no answer came that can be read. It may have been done.
    #[error("no answer: {0}")]
    NoAnswer(String),
    /// The other program does not take the call, and has done nothing.
    #[error("refused: {code}")]
    Refused {
        /// The code of its answer.
        code: ErrorCode,
        /// What it says, for the one who asked.
        message: String,
    },
}

impl std::fmt::Debug for Lost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotReached(why) => f.debug_tuple("NotReached").field(why).finish(),
            Self::NoAnswer(why) => f.debug_tuple("NoAnswer").field(why).finish(),
            Self::Refused { code, .. } => {
                let mut refused = f.debug_struct("Refused");
                refused.field("code", code).finish_non_exhaustive()
            }
        }
    }
}

impl Lost {
    /// The code for an answer that failed because of this.
    #[must_use]
    pub const fn code(&self) -> ErrorCode {
        match self {
            Self::NotReached(_) | Self::NoAnswer(_) => ErrorCode::ServiceUnavailable,
            Self::Refused { code, .. } => *code,
        }
    }
}

/// Why the server's half has no answer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Unserved {
    /// The contract has no such method.
    #[error("there is no such method")]
    NoSuchMethod,
    /// The arguments are not those of the method.
    #[error("{0}")]
    Unreadable(String),
    /// The answer cannot be written as JSON.
    #[error("the answer cannot be sent: {0}")]
    Unwritable(String),
}

/// The arguments of a call, by name.
#[derive(Debug, Default)]
pub struct Arguments(Map<String, Value>, Option<String>);

impl Arguments {
    /// None yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds one.
    #[must_use]
    pub fn with(mut self, name: &str, value: &(impl Serialize + ?Sized)) -> Self {
        match serde_json::to_value(value) {
            Ok(value) => {
                self.0.insert(name.to_owned(), value);
            }
            Err(e) => self.1 = Some(format!("`{name}` cannot be sent: {e}")),
        }
        self
    }
}

/// The arguments of a call as they arrived.
#[derive(Debug)]
pub struct Given(Map<String, Value>);

impl Given {
    /// Reads the JSON object. Nothing at all is an object without arguments.
    ///
    /// # Errors
    /// It is not an object.
    pub fn read(arguments: &[u8]) -> Result<Self, Unserved> {
        if arguments.is_empty() {
            return Ok(Self(Map::new()));
        }
        serde_json::from_slice(arguments)
            .map(Self)
            .map_err(|e| Unserved::Unreadable(format!("the arguments are not an object: {e}")))
    }

    /// Takes the argument `name`. A missing one is `null`: a program that does not know an
    /// argument yet leaves it out.
    ///
    /// # Errors
    /// It has another type.
    pub fn take<T: DeserializeOwned>(&mut self, name: &str) -> Result<T, Unserved> {
        wire::from_value(self.0.remove(name).unwrap_or(Value::Null))
            .map_err(|e| Unserved::Unreadable(format!("`{name}`: {e}")))
    }
}

/// An answer as it travels.
#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Sent<T, E> {
    Ok(T),
    Error(E),
}

/// The same for the reader, which looks into the two parts by itself: a newer program may have
/// written them.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Came {
    Ok(Value),
    Error(Value),
}

/// Writes the answer of a method.
///
/// # Errors
/// It cannot be written as JSON.
pub fn answer<T: Serialize, E: Serialize>(result: Result<T, E>) -> Result<Vec<u8>, Unserved> {
    let sent = match result {
        Ok(value) => Sent::Ok(value),
        Err(error) => Sent::Error(error),
    };
    serde_json::to_vec(&sent).map_err(|e| Unserved::Unwritable(e.to_string()))
}

/// Calls `contract` through `carrier` and reads the answer.
///
/// # Errors
/// The error of the method, or one made of what went wrong on the way.
pub async fn ask<T, E>(
    carrier: &dyn Carrier,
    contract: &'static str,
    method: &'static str,
    cx: Option<&Ctx>,
    arguments: Arguments,
) -> Result<T, E>
where
    T: DeserializeOwned,
    E: DeserializeOwned + From<Lost>,
{
    if let Some(problem) = arguments.1 {
        return Err(Lost::NotReached(problem).into());
    }
    let arguments = serde_json::to_vec(&arguments.0)
        .map_err(|e| Lost::NotReached(format!("the arguments cannot be sent: {e}")))?;
    let call = Call {
        contract,
        method,
        cx,
        arguments: &arguments,
    };
    let came = carrier.carry(call).await?;
    let unreadable = |e: serde_json::Error| {
        let why = wire::why_unread(&e);
        Lost::NoAnswer(format!("{contract}/{method} cannot be read: {why}"))
    };
    match serde_json::from_slice(&came).map_err(unreadable)? {
        Came::Ok(value) => Ok(wire::from_value(value).map_err(unreadable)?),
        Came::Error(value) => Err(wire::from_value(value).map_err(unreadable)?),
    }
}
