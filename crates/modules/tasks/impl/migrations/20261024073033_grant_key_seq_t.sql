-- grant_key_seq_t: harness-tasks may draw numbers of prefix T.
-- Written by `cargo xtask new-prefix`; the sequence is created by harness-graph's 20261024073032_prefix_t.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

GRANT USAGE ON SEQUENCE graph.key_seq_t TO harness_tasks;
