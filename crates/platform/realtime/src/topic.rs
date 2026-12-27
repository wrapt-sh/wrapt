//! Topics (ADR-0005 "Topics"): the names a client subscribes to.
//!
//! [`Topic::parse`] accepts exactly what `parseTopic` in `packages/api-client/src/realtime/topics.ts`
//! accepts, and additionally requires every reference of a ref topic to parse as a
//! [`wrapt_core::refs::Ref`]. Anchored references are allowed here; the subscribe-time
//! authorizer refuses them (ADR-0005 notes, KR8 plan D10) with [`Topic::ref_is_canonical`].

use std::fmt;
use std::str::FromStr;

use wrapt_core::refs::{KeyRef, Ref};

use crate::error::TopicError;

/// A parsed topic. Refs are compared by their canonical text (the parser upper-cases prefixes).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Topic {
    /// `entity:<ref>`: changes of one entity.
    Entity(Ref),
    /// `collection:<name>`: changes of every entity of a REST collection.
    Collection(String),
    /// `links:<ref>`: link changes with the entity as an endpoint.
    Links(Ref),
    /// `user:me`: the caller's own notifications.
    UserMe,
    /// `activity:home`: notable activity of the caller's home.
    ActivityHome,
    /// `activity:<ref>`: activity entries about one entity.
    Activity(Ref),
    /// `project:<slug>`: registry changes of one project (ADR-0112 "Realtime"). The text is a
    /// slug as sent by a client; once a subscription is authorized the connection holds the
    /// project id (a UUID) here, so a rename does not break it.
    Project(String),
    /// `presence:<ref>`: who is looking at an entity.
    Presence(Ref),
    /// `channel:<kind>:<ref>/<stream>`, or `channel:<kind>:<id>` without a stream. The
    /// reference is kept as text: operations use plain ids (`channel:operation:0192d3c5`).
    Channel {
        /// The channel kind (`thread`, `loop-run`, `operation`, ...).
        kind: String,
        /// The thing the channel belongs to.
        reference: String,
        /// The stream within the kind; the last `/` segment.
        stream: Option<String>,
    },
}

impl Topic {
    /// Parses a topic name.
    ///
    /// # Errors
    /// [`TopicError`]: an unknown head, a missing or malformed rest, or a reference that does
    /// not parse.
    pub fn parse(text: &str) -> Result<Self, TopicError> {
        let malformed = || TopicError::Malformed(text.to_owned());
        let Some((head, rest)) = text.split_once(':').filter(|(h, _)| !h.is_empty()) else {
            return Err(malformed());
        };
        if rest.is_empty() {
            return Err(malformed());
        }
        match head {
            "entity" => Ok(Self::Entity(Ref::from_str(rest)?)),
            "collection" => Ok(Self::Collection(rest.to_owned())),
            "links" => Ok(Self::Links(Ref::from_str(rest)?)),
            "presence" => Ok(Self::Presence(Ref::from_str(rest)?)),
            "project" if is_project_key(rest) => Ok(Self::Project(rest.to_owned())),
            "project" => Err(malformed()),
            "user" if rest == "me" => Ok(Self::UserMe),
            "user" => Err(malformed()),
            "activity" if rest == "home" => Ok(Self::ActivityHome),
            "activity" => Ok(Self::Activity(Ref::from_str(rest)?)),
            "channel" => {
                let (kind, body) = rest
                    .split_once(':')
                    .filter(|(k, b)| !k.is_empty() && !b.is_empty())
                    .ok_or_else(malformed)?;
                match body.rsplit_once('/') {
                    None => Ok(Self::Channel {
                        kind: kind.to_owned(),
                        reference: body.to_owned(),
                        stream: None,
                    }),
                    Some((reference, stream)) if !reference.is_empty() && !stream.is_empty() => {
                        Ok(Self::Channel {
                            kind: kind.to_owned(),
                            reference: reference.to_owned(),
                            stream: Some(stream.to_owned()),
                        })
                    }
                    Some(_) => Err(malformed()),
                }
            }
            other => Err(TopicError::UnknownHead(other.to_owned())),
        }
    }

    /// The kind name, matching the `type` of `parseTopic`'s result in the SPA.
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Entity(_) => "entity",
            Self::Collection(_) => "collection",
            Self::Links(_) => "links",
            Self::UserMe => "user",
            Self::ActivityHome => "activity_home",
            Self::Activity(_) => "activity",
            Self::Presence(_) => "presence",
            Self::Project(_) => "project",
            Self::Channel { .. } => "channel",
        }
    }

    /// The reference the topic names, for the ref topics (not channels, whose reference is text).
    #[must_use]
    pub const fn reference(&self) -> Option<&Ref> {
        match self {
            Self::Entity(r) | Self::Links(r) | Self::Activity(r) | Self::Presence(r) => Some(r),
            _ => None,
        }
    }

    /// `false` when the topic's reference carries an anchor (`WG-1#section`, `M-41@01:40`).
    /// Events carry canonical subject refs, so the authorizer refuses anchored topics. Topics
    /// without a reference are canonical.
    #[must_use]
    pub fn ref_is_canonical(&self) -> bool {
        !matches!(
            self.reference(),
            Some(Ref::Key(KeyRef {
                anchor: Some(_),
                ..
            }))
        )
    }
}

/// A project slug (`^[a-z][a-z0-9-]{1,39}$`, ADR-0112) or a UUID (what an authorized subscription
/// holds). Mirrors `parseTopic` in `topics.ts`.
fn is_project_key(text: &str) -> bool {
    let slug = text.len() >= 2
        && text.len() <= 40
        && text.as_bytes()[0].is_ascii_lowercase()
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    slug || uuid::Uuid::parse_str(text).is_ok_and(|u| u.hyphenated().to_string() == text)
}

impl fmt::Display for Topic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Entity(r) => write!(f, "entity:{r}"),
            Self::Collection(name) => write!(f, "collection:{name}"),
            Self::Links(r) => write!(f, "links:{r}"),
            Self::UserMe => f.write_str("user:me"),
            Self::ActivityHome => f.write_str("activity:home"),
            Self::Activity(r) => write!(f, "activity:{r}"),
            Self::Presence(r) => write!(f, "presence:{r}"),
            Self::Project(key) => write!(f, "project:{key}"),
            Self::Channel {
                kind,
                reference,
                stream: None,
            } => {
                write!(f, "channel:{kind}:{reference}")
            }
            Self::Channel {
                kind,
                reference,
                stream: Some(stream),
            } => {
                write!(f, "channel:{kind}:{reference}/{stream}")
            }
        }
    }
}

impl FromStr for Topic {
    type Err = TopicError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The cases of `packages/api-client/src/realtime/topics.test.ts`, copied.
    const PARSES: &[(&str, &str)] = &[
        ("entity:T-205", "entity"),
        ("collection:tasks", "collection"),
        ("links:M-41", "links"),
        ("user:me", "user"),
        ("activity:home", "activity_home"),
        ("activity:T-205", "activity"),
        ("presence:T-205", "presence"),
        ("project:halcyon", "project"),
        ("project:0192d3c5-0000-7000-8000-000000000001", "project"),
        ("channel:thread:TH-1/output", "channel"),
        ("channel:thread:TH-1/delta", "channel"),
        ("channel:loop-run:L-3/run-42/log", "channel"),
        ("channel:meeting:M-41/processing", "channel"),
        ("channel:operation:0192d3c5", "channel"),
        ("channel:web:prop-1/live", "channel"),
    ];

    const REJECTS: &[&str] = &[
        "entity:",
        "user:you",
        "nothing",
        "x:y",
        "channel:thread",
        "channel::x",
        "channel:x",
        "channel::a/b",
        "channel:k:/s",
        "channel:k:s/",
        "channel:k:",
        ":x",
        "",
        "entity:not a ref",
        "links:T-",
        "presence:%",
        "project:",
        "project:Halcyon",
        "project:a",
        "project:1abc",
        "project:has space",
        "project:halcyon/x",
    ];

    #[test]
    fn every_form_parses_and_displays_back() {
        for (text, kind) in PARSES {
            let topic = Topic::parse(text).unwrap_or_else(|e| panic!("{text}: {e}"));
            assert_eq!(topic.kind(), *kind, "{text}");
            assert_eq!(topic.to_string(), *text, "{text}");
        }
    }

    #[test]
    fn channel_parts_follow_the_last_slash() {
        let Topic::Channel {
            kind,
            reference,
            stream,
        } = Topic::parse("channel:loop-run:L-3/run-42/log").expect("parses")
        else {
            panic!("not a channel");
        };
        assert_eq!(kind, "loop-run");
        assert_eq!(reference, "L-3/run-42");
        assert_eq!(stream.as_deref(), Some("log"));
        let Topic::Channel {
            reference, stream, ..
        } = Topic::parse("channel:operation:0192d3c5").expect("parses")
        else {
            panic!("not a channel");
        };
        assert_eq!(reference, "0192d3c5");
        assert_eq!(stream, None);
    }

    #[test]
    fn the_rejected_cases_are_errors() {
        for text in REJECTS {
            assert!(Topic::parse(text).is_err(), "{text:?} should be rejected");
        }
    }

    #[test]
    fn errors_name_the_problem() {
        assert!(matches!(Topic::parse("bogus:x"), Err(TopicError::UnknownHead(h)) if h == "bogus"));
        assert!(matches!(
            Topic::parse("entity:"),
            Err(TopicError::Malformed(_))
        ));
        assert!(matches!(
            Topic::parse("entity:not a ref"),
            Err(TopicError::InvalidRef(_))
        ));
    }

    #[test]
    fn refs_are_compared_by_canonical_text() {
        let a = Topic::parse("entity:t-205").expect("parses");
        let b = Topic::parse("entity:T-205").expect("parses");
        assert_eq!(a, b);
        assert_eq!(a.to_string(), "entity:T-205");
    }

    #[test]
    fn anchored_refs_parse_but_are_not_canonical() {
        let anchored = Topic::parse("entity:WG-1#section").expect("the parser allows anchors");
        assert!(!anchored.ref_is_canonical());
        assert_eq!(anchored.to_string(), "entity:WG-1#section");
        let timed = Topic::parse("links:M-41@01:40").expect("parses");
        assert!(!timed.ref_is_canonical());
        for text in [
            "entity:WG-1",
            "collection:widgets",
            "user:me",
            "activity:home",
            "activity:L-3/run-42",
        ] {
            assert!(
                Topic::parse(text).expect("parses").ref_is_canonical(),
                "{text}"
            );
        }
    }

    #[test]
    fn the_ref_of_a_topic_is_exposed() {
        let topic = Topic::parse("activity:T-205").expect("parses");
        assert_eq!(
            topic.reference().map(ToString::to_string).as_deref(),
            Some("T-205")
        );
        assert_eq!(Topic::parse("user:me").expect("parses").reference(), None);
    }
}
