//! The `wrapt-collab` contract suite (BD1a) over Boards' real store and authority: leader
//! election and fencing, actors, flush, compaction, server operations, hooks, the socket and
//! access changes.

mod suite {
    wrapt_collab::contract_tests!(crate::collab::support::Fixture::new);
}

mod socket {
    wrapt_collab::contract_socket_tests!(crate::collab::support::Fixture::new);
}
