//! The vocabulary of servers a move creates to run Wrapt (OV4g plan D3): where they come from, the
//! states a server row goes through and how a move reaches its target.

macro_rules! words {
    ($(#[$meta:meta])* $name:ident { $($(#[$vmeta:meta])* $variant:ident => $text:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $name {
            $($(#[$vmeta])* $variant),+
        }

        impl $name {
            /// Every value, in declaration order.
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            /// The text stored in the database and sent over the wire.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self { $($name::$variant => $text),+ }
            }

            /// Parses the stored text.
            #[must_use]
            pub fn parse(text: &str) -> Option<Self> {
                match text { $($text => Some($name::$variant),)+ _ => None }
            }
        }
    };
}

words! {
    /// Where a server that runs Wrapt comes from.
    ServerProvider {
        /// Created through DigitalOcean's API.
        DigitalOcean => "digitalocean",
        /// Created by the admin from a filled-in AWS quick-create link.
        Aws => "aws",
        /// Installed into a Kubernetes cluster with one Helm line.
        Kubernetes => "kubernetes",
        /// Installed by one command on the admin's own server.
        Own => "own",
        /// Installed by the runner agent of a machine already paired as a runner (OV4g2).
        Paired => "paired",
    }
}

words! {
    /// Where a server row stands.
    ServerState {
        /// Recorded; the provider has not answered yet.
        Requested => "requested",
        /// The provider accepted it and builds it.
        Creating => "creating",
        /// The machine is up and installs Wrapt.
        Installing => "installing",
        /// Waiting for the names to point at the server.
        WaitingDns => "waiting_dns",
        /// Waiting for the certificate.
        WaitingTls => "waiting_tls",
        /// The server answers; the move is being connected.
        Answering => "answering",
        /// The move is connected to it.
        Connected => "connected",
        /// It did not work; the reason is on the row.
        Failed => "failed",
        /// The machine disappeared at the provider.
        Gone => "gone",
        /// Being destroyed.
        Destroying => "destroying",
        /// Destroyed at the provider.
        Destroyed => "destroyed",
        /// Wrapt forgot it.
        Released => "released",
    }
}

impl ServerState {
    /// A state the reconcile job still works on.
    #[must_use]
    pub const fn is_unsettled(self) -> bool {
        matches!(
            self,
            Self::Requested
                | Self::Creating
                | Self::Installing
                | Self::WaitingDns
                | Self::WaitingTls
                | Self::Answering
        )
    }

    /// A state in which the server no longer holds anything to move to.
    #[must_use]
    pub const fn is_over(self) -> bool {
        matches!(
            self,
            Self::Failed | Self::Gone | Self::Destroyed | Self::Released
        )
    }
}

words! {
    /// What kind of address a server answers at.
    AddressKind {
        /// The admin's own domain, with a public certificate.
        Domain => "domain",
        /// A private address or a local name, with a certificate from the server's own authority.
        HomeNetwork => "home_network",
    }
}

words! {
    /// How a move reaches its target.
    Via {
        /// HTTPS with a public certificate (the default).
        Https => "https",
        /// HTTPS to a home network server: its certificate has no public chain.
        HomeNetwork => "home_network",
        /// The way back: the computer dials the server.
        Reverse => "reverse",
        /// Over the paired machine's runner link, to the Wrapt that machine runs (OV4g2).
        Link => "link",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_paired_machine_is_a_provider_and_the_link_is_a_way() {
        assert_eq!(
            ServerProvider::parse("paired"),
            Some(ServerProvider::Paired)
        );
        assert_eq!(ServerProvider::Paired.as_str(), "paired");
        assert!(ServerProvider::ALL.contains(&ServerProvider::Paired));
        assert_eq!(Via::parse("link"), Some(Via::Link));
        assert_eq!(Via::Link.as_str(), "link");
        assert!(Via::ALL.contains(&Via::Link));
        // The old words keep reading as before.
        for word in ["digitalocean", "aws", "kubernetes", "own"] {
            assert!(ServerProvider::parse(word).is_some(), "{word}");
        }
        for word in ["https", "home_network", "reverse"] {
            assert!(Via::parse(word).is_some(), "{word}");
        }
    }
}
