Core wire fixtures copied from `crates/modules/threads/api/tests/threads_api/snapshots/`.
The tests read the JSON after the snapshot metadata. Events and archive deliveries
remain opaque JSON. Seats and agent credentials deserialize into local, redacted types
in `protocol.rs`; threadd has no dependency on the unmerged core crate.

`contract__sandbox_credentials.snap` and `contract__repo_config.snap` are refreshed on 2026-12-26
(`credentials` and `harness_opt_in`; the credentials fixture leaves out the GitHub part).

`contract__thread_binding.snap` and `contract__thread_binding_loop_run.snap` carry
`kind` and `skills`.

Both binding snapshots are refreshed again on 2026-12-19 (`thread_id`, which threadd binds its
command journal to).
