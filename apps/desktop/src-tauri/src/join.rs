//! What a person typed into "Join an existing Wrapt" (OV3, D3): an invite link, a bare origin or
//! a host name, or a refusal. Pure: the shell does the version check, the entry and the opening.

use url::{Host, Url};

use crate::origin::{MAX_PATH_LEN, Origin};

/// What the input means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// An invite link of an instance: `origin` is where it lives, `url` is the text as given
    /// (the fragment, which carries the invite, included).
    Invite { origin: Origin, url: String },
    /// An address: the instance's sign-in opens.
    Bare(Origin),
}

impl Target {
    #[must_use]
    pub const fn origin(&self) -> &Origin {
        match self {
            Self::Invite { origin, .. } | Self::Bare(origin) => origin,
        }
    }
}

/// Why the input was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum JoinError {
    #[error("This is not a Wrapt address or invite link.")]
    Invalid,
    /// `http` for a host that is not this computer.
    #[error("This is not a Wrapt address or invite link.")]
    Insecure,
    #[error("This is not a Wrapt address or invite link.")]
    Userinfo,
    /// A query, a path or a fragment on a bare address.
    #[error("This is not a Wrapt address or invite link.")]
    NotAnOrigin,
    /// The Wrapt this app runs on this computer: it opens from Start.
    #[error("This is the Wrapt on this computer. Open it from Start instead.")]
    Own,
}

/// Reads `input`. `local_origin` is the address of the Wrapt this app runs, when there is one.
///
/// # Errors
/// [`JoinError`] for anything that is not an invite link, an `https` (or loopback `http`)
/// address, or a host name, and for the local Wrapt's own address.
pub fn parse(input: &str, local_origin: Option<&Origin>) -> Result<Target, JoinError> {
    let text = input.trim();
    if text.is_empty()
        || text.len() > MAX_PATH_LEN
        || text.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(JoinError::Invalid);
    }
    let target = if text.contains("://") {
        parse_url(text)?
    } else {
        // A host name: https is assumed, and only an address is accepted (an invite link
        // needs its scheme, so nothing is guessed for it).
        match parse_url(&format!("https://{text}"))? {
            Target::Bare(origin) => Target::Bare(origin),
            Target::Invite { .. } => return Err(JoinError::NotAnOrigin),
        }
    };
    if local_origin.is_some_and(|local| is_own(target.origin(), local)) {
        return Err(JoinError::Own);
    }
    Ok(target)
}

fn is_loopback(url: &Url) -> bool {
    matches!(
        url.host(),
        Some(Host::Domain("localhost"))
            | Some(Host::Ipv4(std::net::Ipv4Addr::LOCALHOST))
            | Some(Host::Ipv6(std::net::Ipv6Addr::LOCALHOST))
    )
}

fn parse_url(text: &str) -> Result<Target, JoinError> {
    let url = Url::parse(text).map_err(|_| JoinError::Invalid)?;
    match url.scheme() {
        "https" => {}
        "http" if is_loopback(&url) => {}
        "http" => return Err(JoinError::Insecure),
        _ => return Err(JoinError::Invalid),
    }
    if url.host().is_none() {
        return Err(JoinError::Invalid);
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(JoinError::Userinfo);
    }
    if url.path() == "/invite" && url.fragment().is_some_and(|f| !f.is_empty()) {
        let origin =
            Origin::parse(&url.origin().ascii_serialization()).map_err(|_| JoinError::Invalid)?;
        return Ok(Target::Invite {
            origin,
            url: text.to_owned(),
        });
    }
    Origin::parse(text)
        .map(Target::Bare)
        .map_err(|_| JoinError::NotAnOrigin)
}

/// The same address, or the same port on another loopback name (`localhost` and `127.0.0.1`
/// reach the same server).
fn is_own(origin: &Origin, local: &Origin) -> bool {
    if origin == local {
        return true;
    }
    let port = |o: &Origin| {
        Url::parse(o.as_str())
            .ok()
            .and_then(|u| u.port_or_known_default())
    };
    origin.is_loopback()
        && local.is_loopback()
        && origin.as_str().starts_with("http://")
        && local.as_str().starts_with("http://")
        && port(origin).is_some()
        && port(origin) == port(local)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn origin(text: &str) -> Origin {
        Origin::parse(text).unwrap()
    }

    #[test]
    fn an_invite_link_keeps_its_text_and_its_fragment() {
        for (input, expected) in [
            (
                "https://work.example/invite#hrn_inv_example",
                "https://work.example",
            ),
            (
                "  https://work.example:8443/invite#hrn_inv_example  ",
                "https://work.example:8443",
            ),
            (
                "http://127.0.0.1:7300/invite#hrn_inv_example",
                "http://127.0.0.1:7300",
            ),
        ] {
            assert_eq!(
                parse(input, None),
                Ok(Target::Invite {
                    origin: origin(expected),
                    url: input.trim().to_owned()
                }),
                "{input}"
            );
        }
    }

    #[test]
    fn a_bare_origin_is_an_address() {
        for (input, expected) in [
            ("https://work.example", "https://work.example"),
            ("https://work.example/", "https://work.example"),
            ("HTTPS://Work.Example:443", "https://work.example"),
            ("http://localhost:7300", "http://localhost:7300"),
        ] {
            assert_eq!(
                parse(input, None),
                Ok(Target::Bare(origin(expected))),
                "{input}"
            );
        }
    }

    #[test]
    fn a_host_name_assumes_https() {
        for (input, expected) in [
            ("work.example", "https://work.example"),
            ("Work.Example:8443", "https://work.example:8443"),
            (" work.example ", "https://work.example"),
        ] {
            assert_eq!(
                parse(input, None),
                Ok(Target::Bare(origin(expected))),
                "{input}"
            );
        }
    }

    #[test]
    fn http_on_a_host_that_is_not_this_computer_is_refused() {
        for input in [
            "http://work.example",
            "http://work.example/invite#hrn_inv_example",
            "http://192.0.2.1:7300",
        ] {
            assert_eq!(parse(input, None), Err(JoinError::Insecure), "{input}");
        }
    }

    #[test]
    fn userinfo_is_refused() {
        for input in [
            "https://user@work.example",
            "https://user:pw@work.example/invite#hrn_inv_example",
            "user@work.example",
        ] {
            assert!(
                matches!(
                    parse(input, None),
                    Err(JoinError::Userinfo | JoinError::NotAnOrigin)
                ),
                "{input}"
            );
        }
        assert_eq!(
            parse("https://user@work.example", None),
            Err(JoinError::Userinfo)
        );
    }

    #[test]
    fn a_query_a_path_or_a_fragment_on_a_bare_address_is_refused() {
        for input in [
            "https://work.example/?a=1",
            "https://work.example/t/T-1",
            "https://work.example/invite",
            "https://work.example/invite#",
            "https://work.example/invite/#hrn_inv_example",
            "https://work.example/#x",
            "work.example/t/T-1",
            "work.example?a=1",
            // An invite link needs its scheme: nothing is guessed for it.
            "work.example/invite#hrn_inv_example",
        ] {
            assert_eq!(parse(input, None), Err(JoinError::NotAnOrigin), "{input}");
        }
    }

    #[test]
    fn other_input_is_invalid() {
        for input in [
            "",
            "   ",
            "not a url",
            "javascript:alert(1)",
            "ftp://work.example",
            "file:///etc/passwd",
            "wrapt://work.example",
            "https://",
            "https://work.example:0",
            "https://work.example\n/invite#a",
        ] {
            assert!(parse(input, None).is_err(), "{input:?}");
        }
        assert_eq!(parse("", None), Err(JoinError::Invalid));
        assert_eq!(parse("ftp://work.example", None), Err(JoinError::Invalid));
        assert_eq!(parse("not a url", None), Err(JoinError::Invalid));
    }

    #[test]
    fn the_local_wrapt_is_refused_in_every_form_and_alone() {
        let local = origin("http://127.0.0.1:7300");
        for input in [
            "http://127.0.0.1:7300",
            "http://127.0.0.1:7300/",
            "http://127.0.0.1:7300/invite#hrn_inv_example",
            // The same port under another loopback name is the same server.
            "http://localhost:7300",
        ] {
            assert_eq!(parse(input, Some(&local)), Err(JoinError::Own), "{input}");
        }
        // Another port, or another host, is not.
        assert!(parse("http://127.0.0.1:7301", Some(&local)).is_ok());
        assert!(parse("https://work.example", Some(&local)).is_ok());
        // Without a local Wrapt nothing is its own.
        assert!(parse("http://127.0.0.1:7300", None).is_ok());
    }

    #[test]
    fn the_local_refusal_says_to_open_it_from_start() {
        assert_eq!(
            JoinError::Own.to_string(),
            "This is the Wrapt on this computer. Open it from Start instead."
        );
        assert_eq!(
            JoinError::Invalid.to_string(),
            "This is not a Wrapt address or invite link."
        );
    }
}
